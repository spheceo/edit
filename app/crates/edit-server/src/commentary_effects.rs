//! `commentary_reverb_out` (commentary_effects.ts, the `reverb-out` add-on): a source clip's last words warping out in
//! reverb while the picture fades to black, a pause, then the narration ("This makes it seem a bit more disturbing").
//!
//! The words from `from` to the clip's end are cut from its sound's media, slowed and lowered a little (0.9), sent
//! into close early reflections and then a long train of echoes, darkened and faded over their last 1.2 s (FFmpeg,
//! two minutes at most; the take is kept in the project's media folder, `reverb/`, and reused). Room for the tail
//! (`tail`, 0.8–5 s, 2.2 by default) and the pause (`hold`, 0–3 s, 0.5) is put into the timeline at the clip's end;
//! the original sound stops where the warped take begins, and a black solid fades in over the words and holds
//! through the pause.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use edit_core::{ClipContent, TrackKind};
use serde_json::json;

use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::stable_stringify;
use crate::mcp::tools::common::{blocking, clip_from, live, save};

/// The longest the take may take to make.
const MAKE_TIME: Duration = Duration::from_secs(120);

pub async fn commentary_reverb_out(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project)?;
    let project = &found.project;
    let fps = project.fps();
    let picture = project
        .clip(call.string("clip").unwrap_or_default())
        .filter(|clip| matches!(clip.content, ClipContent::Video { .. }) && clip.link.is_some())
        .cloned()
        .ok_or("commentary_reverb_out needs clip: a source excerpt playing its own sound (its picture clip)")?;
    let sound = project
        .clips
        .iter()
        .find(|clip| {
            clip.id != picture.id
                && clip.link == picture.link
                && matches!(clip.content, ClipContent::Audio { .. })
        })
        .cloned()
        .ok_or_else(|| format!("{} has no sound clip linked to it", picture.id))?;
    let ClipContent::Audio {
        media: sound_media,
        source_in,
        speed,
        volume_db,
        ..
    } = &sound.content
    else {
        return Err(format!("{} has no sound clip linked to it", picture.id).into());
    };
    let from = call.number("from").map_or(f64::NAN, f64::round) as i64;
    if call.number("from").is_none() || !(from > picture.start && from < picture.end()) {
        return Err(
            "from is the timeline frame where the words to warp out begin, inside the clip".into(),
        );
    }
    let tail = call.number("tail").unwrap_or(2.2).clamp(0.8, 5.0);
    let hold = call.number("hold").unwrap_or(0.5).clamp(0.0, 3.0);
    let media = project
        .media(sound_media)
        .cloned()
        .ok_or_else(|| format!("no media {sound_media}"))?;
    // Its last words from `from` to the clip's end, in the media's own seconds.
    let source_from = source_in + ((from - sound.start) as f64 / fps) * speed;
    let seconds = ((sound.end() - from) as f64 / fps) * speed;
    let dir = call.app.store.uploads_dir(&call.project).join("reverb");
    let out = dir.join(format!(
        "reverb-v2-{}-{source_from:.2}-{seconds:.2}-{tail}.wav",
        media.id
    ));
    let total = seconds / 0.9 + tail;
    let (made, source) = (out.clone(), media.path.clone());
    blocking(move || {
        if made.is_file() {
            return Ok(());
        }
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let input = Path::new(&source);
        let mut argv: Vec<String> = vec![
            edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-y".into(),
        ];
        if edit_engine::util::is_url(input) {
            argv.extend(["-protocol_whitelist".to_owned(), edit_engine::util::protocols(input).to_owned()]);
            argv.extend(edit_engine::util::url_args(input).iter().map(|arg| (*arg).to_owned()));
        }
        // Close early reflections, then a long train of echoes into the pause, darkened, fading over its last 1.2 s.
        let filter = format!(
            "aresample=48000,asetrate=48000*0.9,aresample=48000,apad=pad_dur={tail},aecho=0.8:0.9:50|90|140|200:0.55|0.5|0.45|0.4,aecho=0.8:0.88:260|520|780|1040|1300|1560|1820:0.6|0.5|0.42|0.34|0.26|0.18|0.12,lowpass=f=5200,afade=t=out:st={:.2}:d=1.2",
            (total - 1.2).max(0.0)
        );
        argv.extend([
            "-ss".to_owned(),
            format!("{source_from:.3}"),
            "-t".to_owned(),
            format!("{seconds:.3}"),
            "-i".to_owned(),
            source,
            "-vn".to_owned(),
            "-af".to_owned(),
            filter,
            "-t".to_owned(),
            format!("{total:.3}"),
            "-ac".to_owned(),
            "2".to_owned(),
            made.to_string_lossy().into_owned(),
        ]);
        match crate::process::run(&argv, MAKE_TIME) {
            Ok(done) if done.status.success() && made.is_file() => Ok(()),
            Ok(done) => {
                let _ = std::fs::remove_file(&made);
                Err(format!(
                    "the reverb couldn't be made: {}",
                    crate::process::last_line(&done.stderr_text(), "FFmpeg failed")
                ))
            }
            Err(error) => Err(format!("the reverb couldn't be made: {error}")),
        }
    })
    .await?;
    let (app, project_id) = (std::sync::Arc::clone(&call.app), call.project.clone());
    let warped_media = blocking(move || {
        let imported = crate::import::import_paths(
            &app,
            &project_id,
            &[out.to_string_lossy().into_owned()],
            false,
            crate::mcp::ORIGIN,
        )?;
        imported
            .added
            .first()
            .cloned()
            .ok_or_else(|| imported.errors.join("; "))
    })
    .await?;
    let volume = *volume_db;
    let (picture_id, sound_id) = (picture.id.clone(), sound.id.clone());
    let tool = call.clone();
    let done = blocking(move || {
        save(&tool, |edited| {
            let cut = edited
                .clip(&picture_id)
                .map(edit_core::Clip::end)
                .ok_or("the clip went while the reverb was made")?;
            // Room for the tail and the pause before what follows.
            let room = ((tail + hold) * fps).round() as i64;
            crate::word_cuts::insert_time(edited, cut, room, &HashSet::new(), &HashSet::new());
            // The original sound stops where the warped words begin; the warped take plays on into the room.
            let track = {
                let sound = edited
                    .clips
                    .iter_mut()
                    .find(|clip| clip.id == sound_id)
                    .ok_or("the sound clip went while the reverb was made")?;
                sound.duration = from - sound.start;
                sound.track.clone()
            };
            let took = ((seconds / 0.9 + tail) * fps).round() as i64;
            let warped = edited.fresh_id("c");
            edited.clips.push(clip_from(
                json!({ "id": warped, "type": "audio", "name": "Janitor · reverb out", "media": warped_media, "track": track, "start": from, "duration": took, "source_in": 0, "volume_db": volume, "fade_in": 0, "fade_out": 0 }),
                "",
            )?);
            // The picture fades to black from the words, and stays black through the pause.
            let black = edited.fresh_id("c");
            let over = edited.add_track(TrackKind::Video);
            edited.clips.push(clip_from(
                json!({ "id": black, "track": over, "type": "solid", "name": "Janitor · fade to black", "fill": [0, 0, 0, 1], "start": from, "duration": cut + room - from, "fade_in": (cut - from).min((0.5 * fps).round() as i64) }),
                "",
            )?);
            Ok(json!({ "warped": warped, "black": black, "inserted_frames": room }))
        })
        .map(|(_, done)| done)
    })
    .await?;
    let mut said = done;
    if let Some(fields) = said.as_object_mut() {
        fields.insert(
            "note".to_owned(),
            json!("The words warp out into reverb over a fade to black, then a pause before the narration. Listen to it once."),
        );
    }
    Ok(text(stable_stringify(&said)))
}
