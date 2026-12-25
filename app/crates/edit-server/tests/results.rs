//! What the agent checks finished work with (mcp/tools/results.rs), on real files: a sound on the timeline that never
//! reached the export, and a pop-up left on screen just before its removal starts.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use std::path::Path;

use common::{Client, Home};
use serde_json::{json, Value};

/// FFmpeg run with `args`; false when this one can't.
fn ffmpeg(args: &[&str], to: &Path) -> bool {
    std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(to)
        .status()
        .is_ok_and(|status| status.success())
}

async fn tool(client: &Client, id: &str, name: &str, args: Value) -> (bool, String) {
    let answer = client
        .post(
            &format!("/mcp?project={id}"),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }),
        )
        .await;
    let result = answer.json()["result"].clone();
    let said = result["content"][0]["text"].as_str().unwrap_or_default();
    (result["isError"] == json!(true), said.to_owned())
}

/// `media` and `clips` put in project `id`, each clip on the first track of its kind that's free.
fn lay(client: &Client, id: &str, media: Value, clips: Value) {
    client
        .app
        .store
        .update(id, "ui-1", |project| {
            let mut whole = serde_json::to_value(&*project).unwrap();
            whole["media"] = media;
            whole["clips"] = clips;
            whole["tracks"] = json!([
                { "id": "v1", "kind": "video" },
                { "id": "a1", "kind": "audio" },
                { "id": "a2", "kind": "audio" },
            ]);
            *project = serde_json::from_value(whole).map_err(|error| error.to_string())?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sound_the_export_never_got_is_told_from_the_file() {
    if common::ffmpeg().is_none() {
        return;
    }
    let (home, dir) = (Home::new(), tempfile::tempdir().unwrap());
    let client = Client::open(&home);
    let id = client.new_project("One").await;
    let at = |name: &str| dir.path().join(name);
    let sound = |filter: &str, name: &str| {
        assert!(ffmpeg(
            &["-f", "lavfi", "-i", filter, "-ar", "48000", "-ac", "2"],
            &at(name)
        ));
    };
    sound(
        "anoisesrc=d=8:c=pink:a=0.3:seed=1,aformat=sample_rates=48000",
        "bed.wav",
    );
    sound(
        "anoisesrc=d=1:c=white:a=0.1:seed=2,aformat=sample_rates=48000",
        "typing.wav",
    );
    let (bed, typing) = (at("bed.wav"), at("typing.wav"));
    let media = |id: &str, path: &Path, seconds: f64| json!({ "id": id, "name": id, "path": path, "kind": "audio", "duration": seconds, "width": 0, "height": 0, "fps": 0.0, "has_audio": true });
    let clip = |id: &str, track: &str, media: &str, start: f64, seconds: f64| json!({ "id": id, "track": track, "start": (start * 30.0) as i64, "duration": (seconds * 30.0) as i64, "type": "audio", "media": media, "source_in": 0.0, "speed": 1.0, "volume_db": 0.0 });
    lay(
        &client,
        &id,
        json!([media("bed", &bed, 8.0), media("typing", &typing, 1.0)]),
        json!([
            clip("c1", "a1", "bed", 0.0, 8.0),
            clip("c2", "a2", "typing", 3.0, 1.0)
        ]),
    );
    // Exports of it, a little quieter as a loudness setting leaves them: one whole, one without the typing.
    let (bed, typing) = (bed.to_str().unwrap(), typing.to_str().unwrap());
    assert!(ffmpeg(
        &[
            "-i",
            bed,
            "-i",
            typing,
            "-filter_complex",
            "[1]adelay=3000:all=1[t];[0][t]amix=inputs=2:normalize=0,volume=-5dB",
            "-c:a",
            "aac",
            "-b:a",
            "256k"
        ],
        &at("whole.mp4"),
    ));
    assert!(ffmpeg(
        &[
            "-i",
            bed,
            "-af",
            "volume=-5dB",
            "-c:a",
            "aac",
            "-b:a",
            "256k"
        ],
        &at("without.mp4"),
    ));
    let ask = |of: &str| json!({ "start": 1.0, "end": 6.0, "of": of });

    let (failed, said) = tool(&client, &id, "check_sound", ask("edit")).await;
    assert!(!failed, "{said}");
    let typing_line = |said: &str| {
        said.lines()
            .find(|line| line.starts_with("- c2 "))
            .unwrap()
            .to_owned()
    };
    assert!(typing_line(&said).contains("heard"), "{said}");
    assert!(!said.contains("FILE"), "{said}");

    let whole = at("whole.mp4");
    let (failed, said) = tool(&client, &id, "check_sound", ask(whole.to_str().unwrap())).await;
    assert!(!failed, "{said}");
    assert!(typing_line(&said).ends_with("; in the file"), "{said}");
    assert!(!said.contains("differs"), "{said}");

    let without = at("without.mp4");
    let (failed, said) = tool(&client, &id, "check_sound", ask(without.to_str().unwrap())).await;
    assert!(!failed, "{said}");
    assert!(typing_line(&said).ends_with("; NOT IN THE FILE"), "{said}");
    assert!(said.contains("It differs at 3.0–4.0 s"), "{said}");

    let (failed, said) = tool(&client, &id, "check_sound", ask("review")).await;
    assert!(failed && said.contains("hasn't been shared"), "{said}");
    let (failed, said) = tool(
        &client,
        &id,
        "check_sound",
        json!({ "start": 20.0, "end": 25.0 }),
    )
    .await;
    assert!(failed && said.contains("8.0 s long"), "{said}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pop_up_flashing_before_its_removal_is_reported_with_when_and_which() {
    if common::ffmpeg().is_none() {
        return;
    }
    let (home, dir) = (Home::new(), tempfile::tempdir().unwrap());
    let client = Client::open(&home);
    let id = client.new_project("One").await;
    let font = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../edit-render/fonts/Arimo-Bold.ttf"
    );
    // Three frames of it, between two of the half-second looks.
    let draw = format!("drawtext=fontfile={font}:text='SUBSCRIBE NOW':x=80:y=200:fontsize=48:fontcolor=white:enable='between(t,2.1,2.19)'");
    let (cleaned, original) = (
        dir.path().join("cleaned.mp4"),
        dir.path().join("original.mp4"),
    );
    let made = ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0x203040:size=1280x720:rate=30:duration=6",
            "-vf",
            &draw,
            "-pix_fmt",
            "yuv420p",
        ],
        &cleaned,
    );
    // An FFmpeg built without drawtext can't make it.
    if !made {
        return;
    }
    std::fs::copy(&cleaned, &original).unwrap();
    let media = |id: &str, path: &Path| json!({ "id": id, "name": id, "path": path, "kind": "video", "duration": 6.0, "width": 1280, "height": 720, "fps": 30.0, "has_audio": false });
    let mut copy = media("m2", &cleaned);
    copy["cleaned_from"] = json!("m1");
    lay(
        &client,
        &id,
        json!([media("m1", &original), copy]),
        json!([{ "id": "c1", "track": "v1", "start": 0, "duration": 150, "type": "video", "media": "m2", "source_in": 1.0, "speed": 1.0 }]),
    );
    let guide = |bounds: [f64; 4], start: f64, end: f64| json!({ "kind": "subtitle", "bounds": bounds, "start": start, "end": end });
    let state: edit_server::clean::CleanState = serde_json::from_value(json!({
        "version": 5, "width": 1280, "height": 720, "fps": 30.0, "duration": 6.0, "detections": [],
        "projects": { &id: { "guides": [
            guide([0.05, 0.25, 0.4, 0.37], 2.2, 4.0),
            guide([0.6, 0.8, 0.9, 0.9], 3.0, 4.0),
        ] } },
    }))
    .unwrap();
    edit_server::clean::write_state(&client.app, original.to_str().unwrap(), &state);

    let (failed, said) = tool(&client, &id, "find_leftover_text", json!({})).await;
    assert!(!failed, "{said}");
    assert!(
        said.contains("Of 2 things the clean looked for on screen here, 1 left no readable text and 1 still show some"),
        "{said}"
    );
    let line = said.lines().find(|line| line.starts_with("- ")).unwrap();
    assert!(
        line.contains("SUBSCRIBE") && line.contains("your guide 1"),
        "{said}"
    );
    // On the timeline a second earlier than in the footage.
    assert!(line.contains(" 1.1"), "{said}");
    assert!(!said.contains("NOT ALL READ"), "{said}");

    let (failed, said) = tool(
        &client,
        &id,
        "find_leftover_text",
        json!({ "start": 2.0, "end": 4.0 }),
    )
    .await;
    assert!(!failed && said.contains("No text left over"), "{said}");
}
