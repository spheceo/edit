//! A YouTube Short's music (shorts.ts `import_music`; the team, Oct 29: "the music is a bit different", their picks
//! aren't in the Drive library): a song from a YouTube link brought in as sound only and, unless `place: false`, laid
//! under the whole Short.
//!
//! The video is downloaded once (links.rs `fetch`, where every YouTube download is kept), its sound made AAC (192k)
//! in the project's media folder and imported. Laid under: from `from` seconds into the song, `under_speech` LU under
//! the footage's speech (20 by default: a bed), as measured (footage.rs `footage_loudness`, `levels`), between -40 and
//! +12 dB, fading over the last second, the clip's source starting at `from`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use edit_core::ClipContent;

use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::common::{blocking, save};
use crate::mcp::tools::media::{place_sound, Placing};

/// The longest the song's sound may take to make.
const MAKE_TIME: Duration = Duration::from_secs(600);

/// A song from a YouTube link as an audio media of the project: its id, name and seconds.
async fn import_song(call: &ToolCall, url: &str) -> Result<(String, String, f64), String> {
    let Some(id) = crate::script::sources::video_id(url) else {
        return Err("give the song as a YouTube link".to_owned());
    };
    let link = crate::links::Link::YouTube {
        url: format!("https://www.youtube.com/watch?v={id}"),
        id: id.clone(),
    };
    let video = crate::links::fetch(&call.app, &link, None).await?;
    let name = if video.name.trim().is_empty() {
        id
    } else {
        video.name.clone()
    };
    let (app, project, song) = (Arc::clone(&call.app), call.project.clone(), name.clone());
    blocking(move || {
        let uploads = app.store.uploads_dir(&project);
        std::fs::create_dir_all(&uploads).map_err(|error| error.to_string())?;
        let out = uploads.join(format!("{song}.m4a"));
        if !out.is_file() {
            let argv: Vec<String> = vec![
                edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "error".into(),
                "-nostdin".into(),
                "-y".into(),
                "-i".into(),
                video.path.to_string_lossy().into_owned(),
                "-vn".into(),
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                "192k".into(),
                out.to_string_lossy().into_owned(),
            ];
            match crate::process::run(&argv, MAKE_TIME) {
                Ok(done) if done.status.success() => {}
                Ok(done) => {
                    let _ = std::fs::remove_file(&out);
                    return Err(format!(
                        "couldn't make the song's sound: {}",
                        crate::process::last_line(&done.stderr_text(), "FFmpeg failed")
                    ));
                }
                Err(error) => return Err(format!("couldn't make the song's sound: {error}")),
            }
        }
        let imported = crate::import::import_paths(
            &app,
            &project,
            &[out.to_string_lossy().into_owned()],
            false,
            crate::mcp::ORIGIN,
        )?;
        let media =
            imported.added.first().cloned().ok_or_else(|| {
                format!("couldn't import the song: {}", imported.errors.join("; "))
            })?;
        let seconds = app
            .store
            .get(&project)
            .and_then(|live| live.project.media(&media).map(|one| one.duration))
            .unwrap_or(0.0);
        Ok((media, song, seconds))
    })
    .await
}

pub async fn import_music(call: ToolCall) -> Answer {
    let url = call
        .string("url")
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if url.is_empty() {
        return Err("url is required: the song's YouTube link".into());
    }
    let (media, name, seconds) = import_song(&call, &url).await?;
    if call.flag("place") == Some(false) {
        return Ok(text(format!(
            "imported {name} as media {media} ({} s, sound only)",
            seconds.round()
        )));
    }
    let from = call
        .number("from")
        .filter(|from| *from >= 0.0)
        .unwrap_or(0.0);
    let under = call.number("under_speech").unwrap_or(20.0);
    let tool = call.clone();
    let (song, said) = (name.clone(), media.clone());
    let placed = blocking(move || {
        let found = crate::mcp::tools::common::live(&tool.app, &tool.project)?;
        let project = &found.project;
        let length = project.duration() as f64 / project.fps();
        if length <= 0.0 {
            return Err("the timeline is empty: cut the Short first, then place the song".to_owned());
        }
        let track = project.media(&said).ok_or("the song's media went")?;
        let speech = crate::mcp::tools::footage::footage_loudness(project)?;
        let span = length.min(track.duration - from);
        let (measured, _) = crate::mcp::tools::footage::levels(Path::new(&track.path), from, span)?;
        let volume = (speech - under - measured).clamp(-40.0, 12.0);
        let placing = Placing {
            #[allow(clippy::cast_possible_truncation)]
            volume_db: volume as f32,
            seconds: Some(span),
            lead: None,
            fade_out: 1.0,
            color: "green",
        };
        let (_, placed) = save(&tool, |edited| {
            let placed = place_sound(edited, &said, &song, &[], &[0.0], &placing)?;
            // From a later point in the song: its clip starts there.
            if from > 0.0 {
                for clip in &mut edited.clips {
                    if let ClipContent::Audio { media, source_in, .. } = &mut clip.content {
                        if *media == said && clip.start == 0 {
                            *source_in = from;
                        }
                    }
                }
            }
            Ok(placed)
        })?;
        Ok(format!(
            "{placed}; the speech is {speech:.1} LUFS, the song {measured:.1}, so {volume:.1} dB puts it {} LU under",
            crate::mcp::tools::hearing::display(under)
        ))
    })
    .await?;
    Ok(text(format!(
        "imported {name} (media {media}) and laid it under the whole Short: {placed}"
    )))
}
