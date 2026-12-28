//! The media tools (media_tools.ts, edit_tools.ts's sound placing): the team's sound library listed and a sound of it
//! placed (`list_library`, `add_from_library`), Edit's own sound effects placed (`add_sound_effect`), a voice's
//! polish (`voice_polish`), what a stretch measures (`measure_audio`) and a file's source masks (`media_masks`).
//! A sound lands its "hit" marker (else its start) on each time asked, on a free audio track above A1; the same sound
//! already within half a second of a time gives way to it; a music bed longer than its file is tiled through it.
//!
//! Loudness targets use the part that plays and take precedence over manual gain.

use crate::fields::{Fields as _, WriteFields as _};
use edit_formats::JoinText as _;
use std::path::PathBuf;
use std::sync::Arc;

use edit_core::{Clip, ClipContent, LibraryKind, Project, TrackKind};
use serde_json::{json, Value};

use super::common::{blocking, fixed, floor, round, save, strings};
use super::project::free_track_from;
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::{App, ResultMessage};

pub async fn list_library(call: ToolCall) -> Answer {
    let listing = crate::library::list(&call.app, call.flag("refresh").unwrap_or(false)).await?;
    let mut out =
        "The team's sound library (Google Drive). Place one with add_from_library {id}.\n"
            .to_owned();
    let mut heading: Option<(LibraryKind, &str)> = None;
    for sound in &listing.sounds {
        if heading != Some((sound.kind, sound.category.as_str())) {
            heading = Some((sound.kind, sound.category.as_str()));
            out.push_str(&format!(
                "\n{} / {}:\n",
                if sound.kind == LibraryKind::Music {
                    "Music"
                } else {
                    "Sound effects"
                },
                sound.category
            ));
        }
        out.push_str(&format!(
            "- {} | {}{}\n",
            sound.id,
            sound.name,
            sound
                .note
                .as_ref()
                .map_or_else(String::new, |note| format!(" — {note}"))
        ));
    }
    if !listing.guide.is_empty() {
        out.push_str(&format!(
            "\nUsage guide (from the library's Doc):\n{}\n",
            listing.guide
        ));
    }
    Ok(text(out))
}

/// Timeline seconds a sound goes at: `times`, `frames` or `markers` (edit_tools.ts `soundTimes`).
pub fn sound_times(project: &Project, args: &Value) -> Result<Vec<f64>, String> {
    let given = |key: &str| args.get(key).filter(|value| !value.is_null());
    let mut times: Vec<f64> = match given("times") {
        None => Vec::new(),
        Some(value) => {
            serde_json::from_value(value.clone()).map_err(|error| format!("times: {error}"))?
        }
    };
    let fps = project.fps();
    if let Some(value) = given("frames") {
        let frames: Vec<f64> =
            serde_json::from_value(value.clone()).map_err(|error| format!("frames: {error}"))?;
        times.extend(frames.iter().map(|frame| frame / fps));
    }
    if let Some(value) = given("markers") {
        let names = strings(Some(value), "markers: ")?;
        for name in names {
            let mut frames: Vec<i64> = project
                .markers
                .iter()
                .filter(|marker| marker.name.trim().eq_ignore_ascii_case(name.trim()))
                .map(|marker| marker.frame)
                .collect();
            for line in super::edit::marker_listing(project, None) {
                if let Some((own, rest)) = line.split_once(' ') {
                    if own.trim().eq_ignore_ascii_case(name.trim()) {
                        if let Some((_, shown)) = rest.split_once(" → ") {
                            frames.extend(
                                shown
                                    .split([',', ' '])
                                    .map_while(|one| one.parse::<i64>().ok()),
                            );
                        }
                    }
                }
            }
            frames.sort_unstable();
            frames.dedup();
            if frames.is_empty() {
                return Err(format!(
                    "no marker named \"{name}\" on the timeline or shown by a clip; markers: {}",
                    if project.markers.is_empty() {
                        "none (set them with markers add)".to_owned()
                    } else {
                        project
                            .markers
                            .iter()
                            .map(|marker| &marker.name)
                            .join_text(", ")
                    }
                ));
            }
            #[allow(clippy::cast_precision_loss)]
            times.extend(frames.iter().map(|frame| *frame as f64 / fps));
        }
    }
    if times.is_empty() {
        return Err(
            "give times (timeline seconds), frames (timeline frames) or markers (names)".to_owned(),
        );
    }
    if !project.clips.is_empty() {
        #[allow(clippy::cast_precision_loss)]
        let length = project.duration() as f64 / fps;
        let past: Vec<f64> = times
            .iter()
            .copied()
            .filter(|time| *time > length + 1.0)
            .collect();
        if !past.is_empty() {
            let frames_like = past.iter().all(|time| time / fps <= length + 1.0);
            let shown: Vec<String> = past.iter().take(3).map(|time| format!("{time}")).collect();
            return Err(format!(
                "times are timeline SECONDS and the timeline is {} s long; {} {}; nothing placed",
                fixed(length, 1),
                shown.join(", "),
                if frames_like {
                    format!(
                        "look like frames ({} s)",
                        past.iter()
                            .take(3)
                            .map(|time| fixed(time / fps, 2))
                            .join_text(", ")
                    )
                } else {
                    "are past the end".to_owned()
                }
            ));
        }
    }
    Ok(times)
}

/// How a placed sound plays.
pub struct Placing {
    pub volume_db: f32,
    pub seconds: Option<f64>,
    pub lead: Option<f64>,
    pub fade_out: f64,
    pub color: &'static str,
    /// Automatic cues on nearby cuts must not erase each other.
    pub replace_nearby: bool,
}

fn riser(name: &str) -> bool {
    let name = name.to_lowercase();
    [
        "riser", "swell", "build-up", "build up", "buildup", "reverse",
    ]
    .iter()
    .any(|word| name.contains(word))
        || name
            .split(|ch: char| !ch.is_alphanumeric())
            .any(|word| word == "rise")
}

/// Places sound media `media_id` at `times` (edit_tools.ts `placeSound`).
pub fn place_sound(
    project: &mut Project,
    media_id: &str,
    name: &str,
    given: &[edit_core::Marker],
    times: &[f64],
    sound: &Placing,
) -> Result<String, String> {
    let fps = project.fps();
    let media = project.media_mut(media_id).ok_or("sound media vanished")?;
    if media.markers.is_empty() {
        media.markers = given.to_vec();
    }
    let media = media.clone();
    let builds = riser(name);
    let names = format!("{name} {}", media.name);
    let types =
        crate::checks::sounds::is_typing(&names) || names.to_lowercase().contains("keyboard");
    let hit_marker = media
        .markers
        .iter()
        .find(|marker| marker.name == crate::library::HIT);
    let marked = hit_marker.map(|marker| marker.time);
    let climax = marked
        .filter(|hit| *hit >= media.duration * 0.6 && *hit <= media.duration)
        .unwrap_or(media.duration);
    let hit = if builds {
        climax
    } else if types {
        0.0
    } else {
        hit_marker
            .or(media.markers.first())
            .map_or(0.0, |marker| marker.time)
    };
    let from = if builds {
        (media.duration - sound.seconds.unwrap_or(media.duration)).max(0.0)
    } else if let (Some(seconds), true) = (sound.seconds, hit > 0.0) {
        (hit - sound.lead.unwrap_or(seconds / 2.0)).max(0.0)
    } else {
        0.0
    };
    let music = media.library == Some(LibraryKind::Music) || media.duration >= 45.0;
    let bed = music && hit == 0.0;
    let mut length = floor((media.duration - from) * fps).max(1);
    if let Some(seconds) = sound.seconds {
        let asked = round(seconds * fps).max(1);
        length = if bed { asked } else { length.min(asked) };
    }
    let moment_of = |project: &Project, clip: &Clip| -> f64 {
        #[allow(clippy::cast_precision_loss)]
        if builds {
            return clip.end() as f64;
        }
        let Some((own, source_in, _)) = clip.audio_source() else {
            return 0.0;
        };
        let its = project.media(own);
        let its_hit = if types {
            0.0
        } else {
            its.and_then(|its| {
                its.markers
                    .iter()
                    .find(|marker| marker.name == crate::library::HIT)
                    .or(its.markers.first())
            })
            .map_or(0.0, |marker| marker.time)
        };
        #[allow(clippy::cast_precision_loss)]
        let start = clip.start as f64;
        start + (its_hit - source_in) * fps
    };
    let mut placed = Vec::new();
    let mut replaced = 0;
    for time in times {
        let near: Vec<String> = project
            .clips
            .iter()
            .filter(|_| sound.replace_nearby)
            .filter(|clip| {
                #[allow(clippy::cast_precision_loss)]
                let at = if bed {
                    clip.start as f64
                } else {
                    moment_of(project, clip)
                };
                clip.name.as_deref() == Some(name)
                    && clip.is_audio()
                    && (at - time * fps).abs() <= 0.5 * fps
            })
            .map(|clip| clip.id.clone())
            .collect();
        let before = project.clips.len();
        project.clips.retain(|clip| !near.contains(&clip.id));
        replaced += before - project.clips.len();
        let mut start = round((time - (hit - from)) * fps);
        let mut piece_length = length;
        let mut source_in = from;
        if start < 0 {
            #[allow(clippy::cast_precision_loss)]
            {
                source_in = from - start as f64 / fps;
            }
            piece_length += start;
            start = 0;
        }
        if piece_length < 1 {
            continue;
        }
        let mut pieces: Vec<(i64, i64, f64, bool)> = Vec::new();
        if bed {
            let (mut left, mut at, mut source) = (piece_length, start, source_in);
            while left > 0 {
                if floor((media.duration - source) * fps) < 1 {
                    source = 0.0;
                }
                let available = floor((media.duration - source) * fps).max(1);
                let piece = left.min(available);
                pieces.push((at, piece, source, piece == left));
                left -= piece;
                at += piece;
                #[allow(clippy::cast_precision_loss)]
                {
                    source += piece as f64 / fps;
                }
                if source >= media.duration - 0.001 {
                    source = 0.0;
                }
            }
        } else {
            pieces.push((start, piece_length, source_in, true));
        }
        let track = free_track_from(project, TrackKind::Audio, 1, start, start + piece_length);
        for (at, duration, source, last) in pieces {
            let id = project.fresh_id("c");
            let clip: Clip = serde_json::from_value(json!({
                "id": id,
                "track": track,
                "start": at,
                "duration": duration,
                "color": sound.color,
                "name": name,
                "fade_in": 0,
                "fade_out": if last { round(sound.fade_out * fps).min(duration) } else { 0 },
                "type": "audio",
                "media": media_id,
                "source_in": source,
                "speed": 1,
                "volume_db": sound.volume_db,
            }))
            .map_err(|error| format!("the sound's clip: {error}"))?;
            project.clips.push(clip);
        }
        placed.push(format!("{}s", fixed(*time, 2)));
    }
    Ok(format!(
        "placed {name} at {} (replacing {replaced} already near those times)",
        placed.join(", ")
    ))
}

/// Resolve a library effect before the plan is saved. Keep the media in the plan too so dry runs,
/// conflicts and rejected operations leave the live project alone.
pub(super) async fn leak_sounds(
    app: &Arc<App>,
    project: &mut Project,
    times: &[f64],
) -> Result<(), String> {
    use crate::checks::leaks;
    let path = if let Some(media) = project.media.iter().find(|m| leaks::swoosh(m)) {
        let path = PathBuf::from(&media.path);
        crate::drives::present(&path)
            .await
            .or_message()?
            .then_some(path)
    } else {
        None
    };
    let path = match path {
        Some(path) => path,
        None => {
            let listing = crate::library::list(app, false).await?;
            let sound = listing
                .sounds
                .iter()
                .find(|s| {
                    s.kind == LibraryKind::Sfx && (leaks::right(&s.name) || leaks::right(&s.file))
                })
                .ok_or("Swoosh Transition 28 is missing from the sound library")?;
            crate::library::file(app, sound).await?
        }
    };
    let (file, db, hit, duration) = blocking(move || {
        let duration = edit_engine::media::probe(&path)?.duration;
        let db = leaks::gain(&path, duration)?;
        let hit = edit_engine::loudness::blocks(&path)?.loudest_moment();
        Ok((path.to_string_lossy().into_owned(), db, hit, duration))
    })
    .await?;
    let id = if let Some(media) = project
        .media
        .iter()
        .find(|m| m.path == file && leaks::swoosh(m))
    {
        media.id.clone()
    } else {
        let id = project.fresh_id("m");
        project.media.push(serde_json::from_value(json!({"id":id,"path":file,"kind":"audio","name":leaks::NAME,"duration":duration,"library":LibraryKind::Sfx,"has_audio":true})).or_message()?);
        id
    };
    let marker = edit_core::Marker {
        name: crate::library::HIT.into(),
        time: hit,
        note: String::new(),
    };
    #[allow(clippy::cast_possible_truncation)]
    let sound = Placing {
        volume_db: db as f32,
        seconds: None,
        lead: None,
        fade_out: 0.,
        color: "yellow",
        replace_nearby: false,
    };
    place_sound(project, &id, leaks::NAME, &[marker], times, &sound)?;
    Ok(())
}

pub async fn add_from_library(call: ToolCall) -> Answer {
    let Some(sound_id) = call.owned_string("id") else {
        return Err("id is required".into());
    };
    let project = call.live().await?.project;
    let times = sound_times(&project, &call.args)?;
    let sound = crate::library::find(&call.app, &sound_id).await?;
    let media_id =
        crate::library::import_sound(&call.app, &call.project, &sound_id, crate::mcp::ORIGIN)
            .await?;
    let seconds = call.number("seconds").filter(|seconds| *seconds > 0.0);
    let lead = call.number("lead").filter(|lead| *lead >= 0.0);
    let fade_out = call.number_or_zero("fade_out").max(0.0);
    let loudness = call.number("loudness");
    let under = call.number("under_speech");
    let (gain, level) = if loudness.is_some() || under.is_some() {
        let current = call.live().await?.project;
        let id = media_id.clone();
        blocking(move||{
        let (target,prefix)=if let Some(value)=loudness{(value,String::new())}else{
          let speech=super::footage::footage_loudness(&current).map_err(|why|format!("under_speech needs the edit's speech to measure ({why}); give loudness in LUFS instead"))?;
          (speech-under.unwrap_or_default(),format!("; speech is {speech:.1} LUFS"))
        };
        let media=current.media(&id).ok_or("sound media vanished")?;
        let hit=media.markers.iter().find(|m|m.name==crate::library::HIT).map_or(0.,|m|m.time);
        let from=seconds.map_or(0.,|n|(hit-lead.unwrap_or(n/2.)).max(0.));
        let length=seconds.unwrap_or(media.duration).min(media.duration-from);
        let (measured,_)=super::footage::levels(std::path::Path::new(&media.path),from,length)?;
        let db=(target-measured).clamp(-40.,12.);
        Ok((db,format!("{prefix}; it measures {measured:.1} LUFS, so volume {db:+.1} dB puts it at {:.1} LUFS",measured+db)))
      }).await?
    } else {
        (call.number_or_zero("volume_db"), String::new())
    };
    #[allow(clippy::cast_possible_truncation)]
    let placing = Placing {
        replace_nearby: true,
        volume_db: gain as f32,
        seconds,
        lead,
        fade_out,
        color: if sound.kind == LibraryKind::Music {
            "green"
        } else {
            "yellow"
        },
    };
    let name = sound.name.clone();
    // Typing is cut to the lines it's placed on, from where its file is heard.
    let waves = {
        let (app, project) = (Arc::clone(&call.app), call.live().await?.project);
        blocking(move || Ok(crate::checks::sounds::typing_waves(&app, &project))).await?
    };
    let (_, said) = save(&call, |project| {
        let said = place_sound(project, &media_id, &name, &[], &times, &placing)?;
        crate::checks::sounds::fit_typing(project, &waves);
        Ok(said)
    })?;
    Ok(text(format!("{said}{level}")))
}

/// Edit's own sound effects (sfx.ts): the name, the file in assets/sfx and its hit (seconds).
const SOUNDS: [(&str, &str, f64); 2] = [
    ("shutter", "shutter.wav", 0.085),
    ("whoosh-3", "whoosh-3.mp3", 0.95),
];

/// FNV-1a (64-bit) over `data`, its low 32 bits (sfx.ts `fnv1a32`: how the files have always been named).
fn fnv1a32(data: &[u8]) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    u32::try_from(hash & 0xffff_ffff).unwrap_or(0)
}

fn sound_bytes(file: &str) -> Option<&'static [u8]> {
    match file {
        "shutter.wav" => Some(include_bytes!("../../../../../assets/sfx/shutter.wav")),
        "whoosh-3.mp3" => Some(include_bytes!("../../../../../assets/sfx/whoosh-3.mp3")),
        _ => None,
    }
}

/// The sound's file in `<home>/sfx`, written if missing (sfx.ts `path`).
pub(super) fn sound_path(app: &App, file: &str) -> Result<PathBuf, String> {
    let data = sound_bytes(file).ok_or_else(|| format!("no sound file {file}"))?;
    let (stem, extension) = file.rsplit_once('.').unwrap_or((file, "wav"));
    let out = app
        .store
        .home()
        .join("sfx")
        .join(format!("{stem}-{:08x}.{extension}", fnv1a32(data)));
    if std::fs::read(&out).ok().as_deref() != Some(data) {
        std::fs::create_dir_all(app.store.home().join("sfx")).or_message()?;
        crate::files::write_atomic(&out, data).or_message()?;
    }
    Ok(out)
}

pub async fn add_sound_effect(call: ToolCall) -> Answer {
    let Some(name) = call.owned_string("sound") else {
        return Err("sound is required".into());
    };
    let Some((_, file, hit)) = SOUNDS.iter().find(|(own, _, _)| *own == name).copied() else {
        return Err(format!(
            "no sound {name}; use one of {}",
            SOUNDS.iter().map(|(own, _, _)| *own).join_text(", ")
        )
        .into());
    };
    let project = call.live().await?.project;
    let times = sound_times(&project, &call.args)?;
    #[allow(clippy::cast_possible_truncation)]
    let volume_db = call.number_or_zero("volume_db") as f32;
    let tool = call.clone();
    let media_id = blocking(move || {
        let path = sound_path(&tool.app, file)?;
        let imported = crate::changes::as_call(&tool.tool, &tool.caller.key, || {
            crate::import::import_paths(
                &tool.app,
                &tool.project,
                &[path.to_string_lossy().into_owned()],
                false,
                crate::mcp::ORIGIN,
            )
        })?;
        imported
            .added
            .first()
            .cloned()
            .ok_or_else(|| format!("couldn't import {file}: {:?}", imported.errors))
    })
    .await?;
    let marker = edit_core::Marker {
        time: hit,
        name: crate::library::HIT.to_owned(),
        note: String::new(),
    };
    let placing = Placing {
        replace_nearby: true,
        volume_db,
        seconds: None,
        lead: None,
        fade_out: 0.0,
        color: "yellow",
    };
    let (_, said) = save(&call, |project| {
        place_sound(
            project,
            &media_id,
            &name,
            std::slice::from_ref(&marker),
            &times,
            &placing,
        )
    })?;
    Ok(text(said))
}

pub async fn voice_polish(call: ToolCall) -> Answer {
    let preset = call.string("preset").unwrap_or("crisp").to_owned();
    if preset != "crisp" && preset != "none" {
        return Err("preset is \"crisp\" or \"none\" (\"none\" takes it off)".into());
    }
    let project = call.live().await?.project;
    let mut sounds: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if call.flag("all_voiceovers") == Some(true) {
        for clip in &project.clips {
            let voiced = matches!(&clip.content, ClipContent::Audio { media, .. }
                if project.media(media).is_some_and(|media| media.spoken_by.is_some()))
                || clip
                    .name
                    .as_deref()
                    .is_some_and(|name| name.to_lowercase().contains("voice"));
            if voiced {
                sounds.insert(clip.id.clone());
            }
        }
        crate::reject_if(sounds.is_empty(), "no voice-over in this edit")?;
    }
    if let Some(track) = call.string("track") {
        let found = project
            .tracks
            .iter()
            .find(|one| one.id == track || project.track_label(&one.id).as_deref() == Some(track));
        let Some(found) = found.filter(|one| one.kind == TrackKind::Audio) else {
            return Err(format!("no audio track {track}").into());
        };
        sounds.extend(
            project
                .clips
                .iter()
                .filter(|clip| clip.track == found.id)
                .map(|clip| clip.id.clone()),
        );
    }
    if call.arg("clips").is_some() {
        for id in strings(call.args.get("clips"), "clips: ")? {
            let Some(clip) = project.clip(&id) else {
                return Err(format!("no clip {id}").into());
            };
            let found: Vec<String> = if clip.is_audio() {
                vec![clip.id.clone()]
            } else {
                project
                    .clips
                    .iter()
                    .filter(|other| {
                        other.is_audio() && clip.link.is_some() && other.link == clip.link
                    })
                    .map(|other| other.id.clone())
                    .collect()
            };
            if found.is_empty() {
                return Err(format!("{id} has no sound").into());
            }
            sounds.extend(found);
        }
    }
    if sounds.is_empty() {
        return Err("give clips, a track or all_voiceovers: true".into());
    }
    let ids: Vec<String> = sounds.into_iter().collect();
    let polish = preset != "none";
    save(&call, |project| {
        for clip in &mut project.clips {
            if !ids.contains(&clip.id) {
                continue;
            }
            if let ClipContent::Audio { voice, .. } = &mut clip.content {
                *voice = polish.then_some(edit_core::VoicePolish::Crisp);
            }
        }
        Ok(())
    })?;
    Ok(text(if polish {
        format!(
            "{} clip(s) polished {preset} (heard in playback and the export; the files, words and mutes are as they were, loudness kept): {}",
            ids.len(),
            ids.join(", ")
        )
    } else {
        format!(
            "{} clip(s) as recorded again: {}",
            ids.len(),
            ids.join(", ")
        )
    }))
}

pub async fn measure_audio(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    let fps = project.fps();
    let start = round(call.number_or_zero("start") * fps);
    let end = call
        .number("end")
        .map_or_else(|| project.duration(), |end| round(end * fps));
    let picked = match call.args.get("clip_ids") {
        None => None,
        Some(value) => Some(strings(Some(value), "clip_ids: ")?),
    };
    struct Span {
        clip: String,
        name: String,
        track: String,
        from: f64,
        to: f64,
        path: PathBuf,
        source: f64,
        seconds: f64,
        gain: f64,
    }
    let mut spans = Vec::new();
    for clip in &project.clips {
        if picked
            .as_ref()
            .is_some_and(|picked| !picked.contains(&clip.id))
        {
            continue;
        }
        if project.track(&clip.track).is_none_or(|track| track.muted) {
            continue;
        }
        let Some((media, source_in, speed)) = clip.audio_source() else {
            continue;
        };
        let (from, to) = (clip.start.max(start), clip.end().min(end));
        let Some(media) = project.media(media) else {
            continue;
        };
        if to <= from {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        spans.push(Span {
            clip: clip.id.clone(),
            name: clip.name.clone().unwrap_or_else(|| media.name.clone()),
            track: clip.track.clone(),
            from: from as f64 / fps,
            to: to as f64 / fps,
            path: PathBuf::from(&media.path),
            source: source_in + ((from - clip.start) as f64 / fps) * speed,
            seconds: ((to - from) as f64 / fps) * speed,
            gain: f64::from(clip.volume_db()),
        });
    }
    spans.sort_by(|a, b| {
        a.from
            .partial_cmp(&b.from)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let labels: Vec<(String, String)> = project
        .tracks
        .iter()
        .filter_map(|track| {
            project
                .track_label(&track.id)
                .map(|label| (track.id.clone(), label))
        })
        .collect();
    let lines = blocking(move || {
        edit_engine::loudness::prepare(
            &spans
                .iter()
                .map(|span| span.path.clone())
                .collect::<Vec<_>>(),
        );
        let mut lines = Vec::new();
        for span in &spans {
            let heard = match edit_engine::loudness::blocks(&span.path) {
                Ok(blocks) => {
                    let length = span.seconds.max(0.05);
                    let measured = blocks.span(span.source.max(0.0), length);
                    let level = if length > 3.0 && measured.integrated > -70.0 {
                        Some(measured.integrated)
                    } else if measured.loudest > -70.0 {
                        Some(measured.loudest)
                    } else {
                        None
                    };
                    level.map_or_else(
                        || "that stretch of the sound is silent".to_owned(),
                        |level| format!("{} LUFS", fixed(level + span.gain, 1)),
                    )
                }
                Err(error) => error,
            };
            let track = labels
                .iter()
                .find(|(id, _)| *id == span.track)
                .map_or(span.track.as_str(), |(_, label)| label.as_str());
            lines.push(format!(
                "{} {track} {}–{}s {}: {heard} (volume {}{} dB)",
                span.clip,
                fixed(span.from, 2),
                fixed(span.to, 2),
                span.name,
                if span.gain >= 0.0 { "+" } else { "" },
                fixed(span.gain, 1)
            ));
        }
        Ok(lines)
    })
    .await?;
    Ok(text(if lines.is_empty() {
        "no audio in that span".to_owned()
    } else {
        lines.join("\n")
    }))
}

pub async fn media_masks(call: ToolCall) -> Answer {
    let project = call.live().await?.project;
    let Some(id) = call.owned_string("media_id") else {
        return Err("media_id is required".into());
    };
    let Some(media) = project.media(&id) else {
        return Err(format!("no media {id}").into());
    };
    let Some(given) = call.args.array("masks") else {
        return Err("masks is a list of boxes (empty takes them off)".into());
    };
    let (width, height) = (f64::from(media.width), f64::from(media.height));
    if width <= 0.0 || height <= 0.0 {
        return Err(format!("{id}'s size isn't known yet").into());
    }
    let number = |value: Option<&Value>| {
        value
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
    };
    let mut masks: Vec<Value> = Vec::new();
    for (at, box_value) in given.iter().enumerate() {
        let get = |key: &str| box_value.get(key);
        let (x, y, w, h) = (
            number(get("x")),
            number(get("y")),
            number(get("width")),
            number(get("height")),
        );
        let (Some(x), Some(y), Some(w), Some(h)) = (x, y, w, h) else {
            return Err(format!(
                "masks[{at}] is {{x,y,width,height}} in the media's own pixels, inside its {}x{}",
                media.width, media.height
            )
            .into());
        };
        if x < 0.0 || y < 0.0 || w <= 0.0 || h <= 0.0 || x + w > width + 1.0 || y + h > height + 1.0
        {
            return Err(format!(
                "masks[{at}] is {{x,y,width,height}} in the media's own pixels, inside its {}x{}",
                media.width, media.height
            )
            .into());
        }
        let finite = |name: &str, fallback: f64| -> Result<f64, String> {
            match get(name) {
                None => Ok(fallback),
                Some(value) => number(Some(value))
                    .filter(|value| *value >= 0.0)
                    .ok_or_else(|| format!("masks[{at}].{name} is a number at least 0")),
            }
        };
        let from = number(get("from"));
        let to = number(get("to"));
        if get("from").is_some() && from.is_none_or(|from| from < 0.0) {
            return Err(format!("masks[{at}].from is a source second").into());
        }
        if get("to").is_some() && to.is_none_or(|to| to < 0.0) {
            return Err(format!("masks[{at}].to is a source second").into());
        }
        if let (Some(from), Some(to)) = (from, to) {
            if to <= from {
                return Err(format!("masks[{at}].to is after its from").into());
            }
        }
        let purpose = get("purpose").map(|value| value.as_str().unwrap_or("").to_owned());
        if purpose
            .as_deref()
            .is_some_and(|purpose| !["child", "face", "logo", "label"].contains(&purpose))
        {
            return Err(format!("masks[{at}].purpose is child, face, logo or label").into());
        }
        let radius = finite("radius", 35.0 * (height / 1080.0))?;
        let mut mask = json!({
            "x": x / width,
            "y": y / height,
            "width": w / width,
            "height": h / height,
            "radius": radius,
            "feather": finite("feather", radius * 0.35)?,
            "shape": "rect",
            "mosaic": finite("mosaic", 0.0)?,
            "style": "gaussian",
        });
        if let Some(fields) = mask.as_object_mut() {
            fields.put_some("purpose", purpose);
            fields.put_some("from", from);
            fields.put_some("to", to);
        }
        masks.push(mask);
    }
    let parsed: Vec<edit_core::MediaMask> =
        serde_json::from_value(Value::Array(masks)).map_err(|error| format!("masks: {error}"))?;
    let count = parsed.len();
    save(&call, |project| {
        if let Some(found) = project.media_mut(&id) {
            found.masks = parsed;
        }
        Ok(())
    })?;
    Ok(text(if count == 0 {
        format!("{id}'s masks are off")
    } else {
        format!(
            "{id} has {count} source mask{}: every clip, still, export and effect given this footage hides {}",
            if count == 1 { "" } else { "s" },
            if count == 1 { "that box" } else { "those boxes" }
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_sound_fits_typewriter_audio_from_its_first_frame() {
        let mut project = Project::new("p".into(), "Typing".into(), Default::default());
        project.media.push(
            serde_json::from_value(json!({
                "id": "typing", "name": "Typewriter", "path": "typing.wav",
                "kind": "audio", "duration": 5.0,
                "markers": [{"name": "hit", "time": 1.0, "note": ""}]
            }))
            .unwrap(),
        );
        project.clips.push(
            serde_json::from_value(json!({
                "id": "line", "track": project.tracks[0].id, "start": 60, "duration": 60,
                "type": "text", "text": "abcd",
                "animation": {"preset": "typewriter", "stagger": 3}
            }))
            .unwrap(),
        );
        place_sound(
            &mut project,
            "typing",
            "Keys",
            &[],
            &[2.1],
            &Placing {
                replace_nearby: true,
                volume_db: 0.0,
                seconds: Some(0.5),
                lead: None,
                fade_out: 0.0,
                color: "blue",
            },
        )
        .unwrap();
        // Its file opens with 1.2 s of silence.
        let mut wave = vec![0_u8; 120];
        wave.extend([90; 380]);
        let waves = std::collections::HashMap::from([("typing".to_owned(), wave)]);
        crate::checks::sounds::fit_typing(&mut project, &waves);
        let clip = &project.clips[1];
        assert_eq!((clip.start, clip.duration, clip.fade_out), (60, 10, 2));
        assert!(matches!(
            clip.content,
            ClipContent::Audio { source_in: 1.2, .. }
        ));
    }
}
