//! Cover one narration with B-roll. Scan local openings before the edit, lay out the whole
//! cut-in in one save (or one plan operation), then start optical flow only after it saves.
//! A replacement keeps the breath either side of the voice and one continuous push across shots.

use edit_core::{ClipColor, Media, MediaKind, Project, ScriptBlock, SectionKind, TrackKind};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{collections::BTreeMap, path::Path, time::Duration};

use super::{
    common::{blocking, clip_from, live, round, save},
    footage,
    project::free_track_from,
};
use crate::{
    checks::{
        framing, onscreen, speech,
        view::{float, is_text, is_video, name, View},
    },
    mcp::registry::{text, Answer, ToolCall},
};

const GLIMPSE: f64 = 0.5;
const TEXT_LOOK: f64 = 12.0;
const DISSOLVE: i64 = 12;
const SIZE: usize = 64 * 36;

// Compare adjacent frames with mean brightness removed, as in the seats scan.
fn opening_cut(frames: &[u8], fps: f64, within: f64) -> Option<f64> {
    let mut previous: Option<(&[u8], f64)> = None;
    for (index, frame) in frames.as_chunks::<SIZE>().0.iter().enumerate() {
        let at = float(i64::try_from(index).ok()?) / fps.max(1.);
        if at > within + 1e-6 {
            break;
        }
        let mean = frame.iter().copied().map(f64::from).sum::<f64>() / (64. * 36.);
        if let Some((before, level)) = previous {
            let change = frame
                .iter()
                .zip(before)
                .map(|(&a, &b): (&u8, &u8)| ((f64::from(a) - mean) - (f64::from(b) - level)).abs())
                .sum::<f64>();
            if change / (64. * 36. * 128.) > 0.16 {
                return Some(at);
            }
        }
        previous = Some((frame, mean));
    }
    None
}

type Openings = BTreeMap<String, Option<f64>>;
fn openings(file: &Path) -> Openings {
    std::fs::read(file)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

pub(crate) async fn scan(media: &Media, start: f64) -> Option<f64> {
    let path = Path::new(&media.path);
    let source = media.path.clone();
    let key = ((start * 1000.).round() / 1000.).to_string();
    let lookup = key.clone();
    let (cache, cached) = blocking(move || {
        let cache = edit_engine::util::media_cache(Path::new(&source));
        let cached = cache.as_ref().and_then(|dir| {
            openings(&dir.join("opening-cuts-v1.json"))
                .get(&lookup)
                .copied()
        });
        Ok((cache, cached))
    })
    .await
    .ok()?;
    if let Some(cut) = cached {
        return cut;
    }
    let input = if !media.path.starts_with("https://")
        && !media.path.starts_with("http://")
        && tokio::fs::try_exists(path).await.unwrap_or(false)
    {
        path.to_owned()
    } else {
        let light = cache.as_ref()?.join("preview-light.mp4");
        if !tokio::fs::try_exists(&light).await.unwrap_or(false) {
            return None;
        }
        light
    };
    let fps = if media.fps > 0. {
        media.fps.clamp(1., 60.)
    } else {
        30.
    };
    let output = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::process::Command::from(edit_engine::util::ffmpeg_command())
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-ss",
                &format!("{:.3}", start.max(0.)),
                "-i",
            ])
            .arg(input)
            .args([
                "-map",
                "0:v:0",
                "-t",
                &format!("{:.3}", GLIMPSE + 1.5 / fps),
                "-vf",
                &format!("fps={fps:.3},scale=64:36,format=gray"),
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let cut = opening_cut(&output.stdout, fps, GLIMPSE);
    if let Some(dir) = cache {
        let _ = blocking(move || {
            // Concurrent picks and the audit can finish different openings of the same file.
            let file = dir.join("opening-cuts-v1.json");
            let lock = edit_engine::faces::lock_for(&file);
            let _guard = lock.lock();
            let mut all = openings(&file);
            all.insert(key, cut);
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            edit_engine::util::write_atomic(&file, json!(all).to_string().as_bytes())
                .map_err(|e| e.to_string())
        })
        .await;
    }
    cut
}

fn past_cut(start: f64, cut: Option<f64>, fps: f64) -> f64 {
    match cut {
        Some(at) if at > 0. && at <= GLIMPSE + 1e-6 => {
            ((start + at + 1. / fps.max(1.)) * 1000.).round() / 1000.
        }
        _ => start,
    }
}

fn past_text(start: f64, media: &str, added: Option<onscreen::CreatorText>) -> Result<f64, String> {
    let Some(added) = added else { return Ok(start) };
    if added.from <= start + 0.5 && added.to < start + TEXT_LOOK - 0.2 {
        return Ok(((added.to + 0.1) * 1000.).round() / 1000.);
    }
    let said = if added.text.is_empty() {
        String::new()
    } else {
        format!(" (“{}”)", added.text)
    };
    Err(format!("{media} has the uploader's own text at {:.1}s of the source{said}: choose a stretch outside its intro, captions and typed lines",added.from.max(start)))
}

pub async fn trim_openings(project: &Project, args: &mut Map<String, Value>) -> Result<(), String> {
    let Some(shots) = args.get_mut("shots").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    // Each OCR read already decodes up to three stretches concurrently.
    for pair in shots.chunks_mut(2) {
        match pair {
            [a, b] => {
                tokio::try_join!(trim_shot(project, a), trim_shot(project, b))?;
            }
            [a] => trim_shot(project, a).await?,
            _ => {}
        }
    }
    Ok(())
}

async fn trim_shot(project: &Project, shot: &mut Value) -> Result<(), String> {
    let (Some(media), Some(start)) = (
        shot["media"].as_str().and_then(|id| project.media(id)),
        shot["source_in"].as_f64(),
    ) else {
        return Ok(());
    };
    if !shot["desktop"].is_null()
        || media.kind != MediaKind::Video
        || start < 0.
        || start >= media.duration
    {
        return Ok(());
    }
    let from = past_cut(
        start,
        scan(media, start).await,
        if media.fps > 0. { media.fps } else { 30. },
    );
    let path = media.path.clone();
    let size = (media.width, media.height);
    let added = blocking(move || {
        let indexes = (round(from.floor())..round((from + TEXT_LOOK).ceil())).collect();
        let seen = edit_engine::screen_text::detect(Path::new(&path), size, &indexes)?;
        Ok(onscreen::creator_text(&seen, (from, from + TEXT_LOOK)))
    })
    .await
    .unwrap_or_default();
    shot["source_in"] = json!(past_text(from, &media.name, added)?);
    Ok(())
}

#[derive(Deserialize)]
struct Shot {
    media: Option<String>,
    desktop: Option<Value>,
    #[serde(default)]
    source_in: f64,
    at: Option<f64>,
    name: Option<String>,
    speed: Option<f64>,
    push: Option<[f64; 2]>,
    x: Option<f64>,
    y: Option<f64>,
    scale: Option<f64>,
    smooth: Option<bool>,
}
impl Shot {
    fn speed(&self) -> f64 {
        self.speed.unwrap_or(0.8).clamp(0.05, 20.)
    }
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
struct Args {
    cut_in: Value,
    shots: Vec<Shot>,
    #[serde(default = "yes")]
    look: bool,
    into: Option<String>,
    #[serde(default = "yes")]
    dissolve: bool,
    push: Option<[f64; 2]>,
}

struct Cut {
    number: usize,
    card: Option<String>,
    voice: Option<String>,
    start: i64,
    end: i64,
}

fn find(project: &Project, which: &Value) -> Result<Cut, String> {
    let script = project.script.as_ref().ok_or("the project has no script")?;
    let narrations: Vec<_> = script
        .blocks
        .iter()
        .filter_map(|block| match block {
            ScriptBlock::Narration {
                clip, voiceover, ..
            } => Some((clip.as_deref(), voiceover.as_deref())),
            _ => None,
        })
        .collect();
    let index = match which {
        Value::Number(_) => crate::mcp::registry::int_of(which)
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| n.checked_sub(1))
            .filter(|&i| i < narrations.len())
            .ok_or_else(|| format!("cut_in is 1 to {}", narrations.len()))?,
        Value::String(id) => narrations
            .iter()
            .position(|&(card, voice)| card == Some(id.as_str()) || voice == Some(id.as_str()))
            .ok_or_else(|| format!("{id} isn't a cut-in's card or voice-over"))?,
        _ => return Err("cut_in is its number (1-based) or its card's clip id".into()),
    };
    let number = index + 1;
    let &(card, voice) = narrations.get(index).ok_or("no such cut-in")?;
    let card = card.and_then(|id| project.clip(id));
    let voice = voice.and_then(|id| project.clip(id));
    let span = card.or(voice).ok_or_else(|| {
        format!("cut-in {number} has neither a card nor a voice-over on the timeline")
    })?;
    let (mut start, mut end) = (span.start, span.end());
    if card.is_none() {
        let room = round(crate::voiceover::NARRATION_ROOM * project.fps()) + 1;
        let linked = project
            .clips
            .iter()
            .filter(|c| is_video(c) && c.link.is_some() && !name(c).contains("B-roll"));
        start = linked
            .clone()
            .map(|c| c.end())
            .filter(|at| (start - room..=start).contains(at))
            .max()
            .unwrap_or(start);
        end = linked
            .map(|c| c.start)
            .filter(|at| (end..=end.saturating_add(room)).contains(at))
            .min()
            .unwrap_or(end);
    }
    Ok(Cut {
        number,
        card: card.map(|c| c.id.clone()),
        voice: voice.map(|c| c.id.clone()),
        start,
        end,
    })
}

fn spans(cut: &Cut, shots: &[Shot], fps: f64) -> Result<Vec<(i64, i64)>, String> {
    let mut starts = Vec::new();
    for (i, shot) in shots.iter().enumerate() {
        let mut start = match shot.at {
            Some(at) => round(at * fps),
            None if i == 0 => cut.start,
            None => {
                return Err(format!(
                    "shot {} needs at (timeline seconds where it starts)",
                    i + 1
                ))
            }
        };
        if i == 0 && start.abs_diff(cut.start) <= 6 {
            start = cut.start
        }
        starts.push(start);
    }
    if starts.first() != Some(&cut.start) {
        return Err(format!(
            "the first shot must start the cut-in, at {:.2} s",
            float(cut.start) / fps
        ));
    }
    starts.push(cut.end);
    starts
        .array_windows::<2>()
        .enumerate()
        .map(|(i, &[start, end])| {
            if end <= start || end > cut.end {
                return Err(format!(
                    "shot {} has no room: shots start in order inside the cut-in ({:.2}–{:.2} s)",
                    i + 1,
                    float(cut.start) / fps,
                    float(cut.end) / fps
                ));
            }
            Ok((start, end))
        })
        .collect()
}

fn clear(project: &mut Project, cut: &Cut, prefix: &str) -> Vec<String> {
    let broll = format!("{prefix}B-roll");
    let drop = format!("{prefix}vertical drop");
    let mut removed = Vec::new();
    let card = cut.card.as_deref().and_then(|id| project.clip(id)).cloned();
    project.clips.retain(|c| {
        if (name(c).starts_with(&broll) || name(c) == drop)
            && c.start < cut.end.saturating_add(6)
            && cut.start - 6 < c.end()
        {
            return false;
        }
        if let Some(card) = &card {
            if c.id == card.id
                || is_text(c)
                    && ((card.link.is_some() && c.link == card.link)
                        || (c.start == card.start && c.duration == card.duration))
            {
                removed.push(c.id.clone());
                return false;
            }
        }
        true
    });
    // Keep the card id in the script so script resume knows it was already placed.
    removed
}

fn above(project: &mut Project, below: &str, start: i64, end: i64) -> String {
    let skip = project
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video && !t.subtitles)
        .position(|t| t.id == below)
        .unwrap_or(0)
        + 1;
    free_track_from(project, TrackKind::Video, skip, start, end)
}

fn move_voice(project: &mut Project, id: &str) -> Option<Value> {
    let voice = project.clip(id)?;
    let free = project
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Audio)
        .filter(|t| {
            !project.clips.iter().any(|c| {
                c.id != id && c.track == t.id && c.start < voice.end() && voice.start < c.end()
            })
        });
    if let Some(track) = free {
        let own = project.clips.iter_mut().find(|c| c.id == id)?;
        own.track.clone_from(&track.id);
        own.color = ClipColor::Purple;
        Some(json!({"clip":id,"moved_to_a1":true}))
    } else {
        Some(json!({"clip":id,"moved_to_a1":false,"why":"A1 isn't free under it"}))
    }
}

fn check_story(project: &Project, intro_end: i64, placed: &[Value]) -> Result<(), String> {
    let mut said = Vec::new();
    for issue in speech::footage_ahead(&View::new(project), intro_end) {
        let Some((i, shot)) = placed
            .iter()
            .enumerate()
            .find(|(_, shot)| shot.get("clip") == issue.get("clip"))
        else {
            continue;
        };
        let seconds = round(
            issue
                .get("which_plays_at_seconds")
                .and_then(Value::as_f64)
                .unwrap_or_default()
                .floor(),
        );
        said.push(format!(
            "shot {} ({}) shows {}, which only plays at {}:{:02}",
            i + 1,
            shot.get("name").and_then(Value::as_str).unwrap_or_default(),
            issue
                .get("shows")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            seconds / 60,
            seconds % 60
        ));
    }
    if !said.is_empty() {
        return Err(format!("{}: a cut-in shows what the video has reached (an earlier moment, a photo, a graphic), never what's still to come. Nothing placed",said.join("; ")));
    }
    Ok(())
}

fn drop_into(project: &mut Project, start: i64, prefix: &str) -> Result<String, String> {
    let top = project
        .tracks
        .iter()
        .rev()
        .filter(|t| t.kind == TrackKind::Video && !t.subtitles)
        .find(|t| {
            project
                .clips
                .iter()
                .any(|c| c.track == t.id && c.start < start + 3 && start - 3 < c.end())
        })
        .map(|t| t.id.clone())
        .unwrap_or_default();
    let track = above(project, &top, start - 3, start + 3);
    let id = project.fresh_id("c");
    project.clips.push(clip_from(json!({
        "id":id,"track":track,"start":start-3,"duration":6,"color":"blue","name":format!("{prefix}vertical drop"),
        "type":"adjustment","grade":{"exposure":0,"contrast":0,"saturation":0,"temperature":0,"vignette":0},
        "shake":{"preset":"vertical"},"opacity":1
    }),"clip: ")?);
    Ok(id)
}

/// Apply to the caller's working copy. The caller discards it on error and queues smoothing after commit.
pub fn operation(
    project: &mut Project,
    args: &Map<String, Value>,
    smooth: &mut Vec<String>,
) -> Result<Value, String> {
    let args: Args = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|e| format!("arguments: {e}"))?;
    if args.shots.is_empty() {
        return Err("give at least one shot".into());
    }
    for (i, shot) in args.shots.iter().enumerate() {
        if shot.media.is_none() && shot.desktop.is_none() {
            return Err(format!("shot {}: give footage or a picture", i + 1));
        }
    }
    let drop = match args.into.as_deref() {
        Some("drop") => true,
        Some("none") | None => false,
        Some(other) => return Err(format!("into is drop or none, not {other}")),
    };
    let fps = project.fps();
    let cut = find(project, &args.cut_in)?;
    let prefix = format!("Cut-in {} · ", cut.number);
    let spans = spans(&cut, &args.shots, fps)?;
    let intro_end = project
        .script
        .as_ref()
        .filter(|s| {
            s.blocks
                .iter()
                .any(|b| matches!(b, ScriptBlock::Footage { .. }))
        })
        .map(|_| {
            edit_core::sections(project)
                .parts
                .iter()
                .filter(|p| p.kind == SectionKind::Intro)
                .map(|p| p.end)
                .max()
                .unwrap_or(0)
        });
    let [from, to] = args
        .push
        .or_else(|| args.shots.iter().find_map(|s| s.push))
        .unwrap_or([1., 1.1]);
    let zoom = |frame| {
        from + (to - from) * float(frame - cut.start) / float((cut.end - cut.start - 1).max(1))
    };

    // Extend the outgoing shot under the incoming one only for two distinct moments.
    let mut extend = vec![0; args.shots.len()];
    for (i, ((shot, &(start, end)), extra)) in
        args.shots.iter().zip(&spans).zip(&mut extend).enumerate()
    {
        let n = i + 1;
        let id = shot.media.as_deref().unwrap_or_default();
        let media = project.media(id);
        if shot.desktop.is_some() {
            return Err(format!(
                "shot {n}: use a coded effect for a Windows screen, or supply a picture or video"
            ));
        }
        let media = media.ok_or_else(|| format!("shot {n}: no media {id}"))?;
        if media.kind == MediaKind::Audio {
            return Err(format!("shot {n}: {id} is audio"));
        }
        if media.kind == MediaKind::Image {
            if shot.source_in != 0. {
                return Err(format!("shot {n}: a still picture starts at zero"));
            }
            if args.dissolve && n < args.shots.len() {
                *extra = DISSOLVE;
            }
            continue;
        }
        let speed = shot.speed();
        let ends = shot.source_in + float(end - start) / fps * speed;
        if let Some(next) = args.shots.get(n).filter(|_| args.dissolve) {
            let same = shot.media == next.media && (next.source_in - ends).abs() < 2.;
            if !same && media.duration - ends >= float(DISSOLVE) / fps * speed + 0.05 {
                *extra = DISSOLVE
            }
        }
        let needs = float(end - start + *extra) / fps * speed;
        if !shot.source_in.is_finite() || shot.source_in < 0. {
            return Err(format!(
                "shot {n}: source_in must be finite and nonnegative"
            ));
        }
        if shot.source_in + needs > media.duration + 0.05 {
            return Err(format!("shot {n}: {id} runs out at {:.2} s; from {:.2} s at {speed}× this shot needs {needs:.2} s of it",media.duration,shot.source_in));
        }
    }
    let removed = clear(project, &cut, &prefix);
    let lower = free_track_from(project, TrackKind::Video, 1, cut.start, cut.end);
    let upper = if extend.contains(&DISSOLVE) {
        above(project, &lower, cut.start, cut.end)
    } else {
        lower.clone()
    };
    let look = if args.look {
        let track = above(project, &upper, cut.start, cut.end);
        let id = project.fresh_id("c");
        let duration = cut.end - cut.start;
        let fade = round(8. * fps / 30.).min(duration / 4);
        project.clips.push(clip_from(json!({
            "id":id,"track":track,"start":cut.start,"duration":duration,"color":"blue","name":format!("{prefix}B-roll look"),
            "type":"adjustment","grade":{"exposure":0,"contrast":0,"saturation":-0.6,"temperature":0,"vignette":0.3},
            "fade_in":fade,"fade_out":fade,"opacity":1
        }),"clip: ")?);
        Some(id)
    } else {
        None
    };

    let mut placed = Vec::new();
    let mut on_upper = false;
    let mut previous = 0;
    for (i, ((shot, (start, end)), extra)) in args.shots.iter().zip(spans).zip(extend).enumerate() {
        if previous > 0 {
            on_upper = !on_upper
        }
        let duration = end - start + extra;
        let label = shot
            .name
            .clone()
            .unwrap_or_else(|| format!("shot {}", i + 1));
        let id = project.fresh_id("c");
        let media = project
            .media(shot.media.as_deref().unwrap_or_default())
            .ok_or("media disappeared")?;
        let speed = if media.kind == MediaKind::Image {
            1.
        } else {
            shot.speed()
        };
        let (fill, x, y) = framing::fill(
            &View::new(project),
            media,
            framing::borders(media).unwrap_or_default(),
        );
        let scale = shot.scale.unwrap_or(1.) * fill;
        let clip = clip_from(
            json!({
                "id":id,"track":if on_upper{&upper}else{&lower},"start":start,"duration":duration,
                "color":"cyan","name":format!("{prefix}B-roll: {label}"),
                "fade_in":if on_upper{previous}else{0},"fade_out":if on_upper{extra}else{0},
                "type":"video","media":media.id,"source_in":shot.source_in,"speed":speed,
                "transform":{"x":shot.x.unwrap_or(x),"y":shot.y.unwrap_or(y),"scale":scale,"rotation":0},"opacity":1,
                "keyframes":{"scale":[{"frame":0,"value":scale*zoom(start),"ease":"linear"},
                    {"frame":(duration-1).max(1),"value":scale*zoom(start+duration-1),"ease":"linear"}]}
            }),
            "clip: ",
        )?;
        if let Some(why) = crate::slowed::compounded_slowdown(project, &clip, None) {
            return Err(format!("shot {}: {why}", i + 1));
        }
        project.clips.push(clip);
        if speed < 0.999 && shot.smooth.unwrap_or_else(crate::slowed::mac_supported) {
            smooth.push(id.clone())
        }
        placed.push(json!({"clip":id,"name":label,"start":float(start)/fps,"end":float(end)/fps,"source":[shot.source_in,shot.source_in+float(duration)/fps*speed]}));
        previous = extra;
    }
    if let Some(end) = intro_end.filter(|&end| cut.start >= end) {
        check_story(project, end, &placed)?
    }
    let dropped = if drop && cut.start >= 3 {
        Some(drop_into(project, cut.start, &prefix)?)
    } else {
        None
    };
    let voice = cut.voice.as_deref().and_then(|id| move_voice(project, id));
    Ok(
        json!({"cut_in":cut.number,"span":[float(cut.start)/fps,float(cut.end)/fps],"shots":placed,"look":look,"vertical_drop":dropped,"removed_card_and_words":removed,"voiceover":voice}),
    )
}

pub async fn cover(call: ToolCall) -> Answer {
    let mut args = super::common::object_of(Some(&call.args));
    trim_openings(&live(&call.app, &call.project)?.project, &mut args).await?;
    let mut smooth = Vec::new();
    let (_, mut report) = save(&call, |project| {
        let report = operation(project, &args, &mut smooth)?;
        let Value::Object(mut report) = report else {
            return Err("missing cut-in report".to_owned());
        };
        let capped = crate::sharpness::cap_zooms(project);
        if !capped.is_empty() {
            report.insert(
                "zoom_capped".into(),
                json!(capped.iter().map(|one| one.said()).collect::<Vec<_>>()),
            );
        }
        Ok(report)
    })?;
    report.insert(
        "smoothing_started".into(),
        json!(footage::smooth_in_background(
            &call.app,
            &call.project,
            &smooth
        )),
    );
    let count = footage::smoothing_count(&call.app, &call.project);
    if count > 0 {
        report.insert(
            "background".into(),
            json!(if count == 1 {
                "Still running: a clip smoothing. Go on with other work.".to_owned()
            } else {
                format!("Still running: {count} clips smoothing. Go on with other work.")
            }),
        );
    }
    Ok(text(format!("{:#}", Value::Object(report))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use edit_core::Settings;

    fn frames(seeds: impl Iterator<Item = usize>) -> Vec<u8> {
        seeds
            .flat_map(|seed| {
                (0..SIZE).map(move |i| u8::try_from((seed + i * 37 + (i % 17) * 11) % 251).unwrap())
            })
            .collect()
    }

    #[test]
    fn scene_cut_inside_first_half_second() {
        let opening = frames((0..20).map(|i| if i < 10 { 20 } else { 180 }));
        assert_eq!(opening_cut(&opening, 30., GLIMPSE), Some(10. / 30.));
        assert_eq!(opening_cut(&opening, 30., 0.2), None);
        let steady = frames((0..20).map(|i| 20 + i % 2));
        assert_eq!(opening_cut(&steady, 30., GLIMPSE), None);
        assert_eq!(past_cut(10., Some(0.2), 30.), 10.233);
        assert_eq!(past_cut(10., Some(0.6), 30.), 10.);
    }

    #[test]
    fn trims_a_leading_title_but_refuses_later_creator_text() {
        let title = |from| {
            Some(onscreen::CreatorText {
                from,
                to: from + 1.,
                text: "MY INTRO".into(),
            })
        };
        assert_eq!(past_text(10., "upload", title(10.)).unwrap(), 11.1);
        assert!(past_text(10., "upload", title(12.))
            .unwrap_err()
            .contains("uploader's own text"));
    }

    fn fixture() -> Project {
        let mut p = Project::new("p".into(), "Cut-in".into(), Settings::default());
        p.media=serde_json::from_value(json!([
            {"id":"m1","name":"b.mp4","path":"/x/b.mp4","kind":"video","duration":600,"width":1920,"height":1080,"fps":30,"has_audio":true},
            {"id":"vo","name":"vo.wav","path":"/x/vo.wav","kind":"audio","duration":20,"has_audio":true}
        ])).unwrap();
        p.clips=serde_json::from_value(json!([
            {"id":"card","track":"v1","start":300,"duration":300,"type":"solid","link":"l9"},
            {"id":"words","track":"v2","start":300,"duration":300,"type":"text","text":"The building.","link":"l9"},
            {"id":"voice","track":"a5","start":300,"duration":300,"type":"audio","media":"vo","name":"Voice-over"}
        ])).unwrap();
        p.script=Some(serde_json::from_value(json!({"blocks":[{"kind":"narration","text":"The building.","clip":"card","voiceover":"voice"}]})).unwrap());
        p
    }
    fn apply(p: &mut Project, args: Value) -> Result<Value, String> {
        operation(p, args.as_object().unwrap(), &mut Vec::new())
    }
    fn shots() -> Value {
        json!({"cut_in":1,"shots":[{"media":"m1","source_in":10},{"media":"m1","source_in":100,"at":15}]})
    }

    #[test]
    fn covers_with_one_push_a_dissolve_and_voice_on_a1() {
        let mut p = fixture();
        let result = apply(&mut p, shots()).unwrap();
        assert_eq!(result["span"], json!([10.0, 20.0]));
        assert_eq!(result["removed_card_and_words"], json!(["card", "words"]));
        assert_eq!(
            result["voiceover"],
            json!({"clip":"voice","moved_to_a1":true})
        );
        assert!(result["vertical_drop"].is_null());
        let voice = p.clip("voice").unwrap();
        assert_eq!(voice.track, "a4");
        assert_eq!(voice.color, ClipColor::Purple);
        let a = p
            .clip(result["shots"][0]["clip"].as_str().unwrap())
            .unwrap();
        let b = p
            .clip(result["shots"][1]["clip"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            (a.start, a.duration, a.fade_in, a.fade_out),
            (300, 162, 0, 0)
        );
        assert_eq!(
            (b.start, b.duration, b.fade_in, b.fade_out),
            (450, 150, 12, 0)
        );
        assert!(View::new(&p).level(b) > View::new(&p).level(a));
        assert!(b.keyframes["scale"][0].value > a.keyframes["scale"][0].value);
        let look = p.clip(result["look"].as_str().unwrap()).unwrap();
        assert_eq!((look.fade_in, look.fade_out), (8, 8));
    }

    #[test]
    fn a_photo_covers_the_narration_without_optical_flow() {
        let mut p = fixture();
        p.media[0].kind = MediaKind::Image;
        p.media[0].duration = 0.;
        let mut smoothing = Vec::new();
        let args = json!({"cut_in":1,"shots":[{"media":"m1","smooth":true}]});
        let result = operation(&mut p, args.as_object().unwrap(), &mut smoothing).unwrap();
        assert!(smoothing.is_empty());
        let clip = p
            .clip(result["shots"][0]["clip"].as_str().unwrap())
            .unwrap();
        assert_eq!(clip.duration, 300);
    }

    #[test]
    fn recovering_keeps_the_breath_around_the_voice() {
        let mut p = fixture();
        let voice = p.clips.iter_mut().find(|c| c.id == "voice").unwrap();
        voice.start = 308;
        voice.duration = 284;
        for (id, start) in [("before", 0), ("after", 600)] {
            p.clips.push(clip_from(json!({"id":id,"track":"v1","start":start,"duration":300,"type":"video","media":"m1","link":id}),"").unwrap());
        }
        let mut args = shots();
        args["into"] = json!("drop");
        let first = apply(&mut p, args).unwrap();
        let mut args = shots();
        args["cut_in"] = json!("card");
        args["shots"][0]["at"] = json!(10);
        let second = apply(&mut p, args).unwrap();
        assert_eq!(second["span"], first["span"]);
        assert!(p.clip(first["vertical_drop"].as_str().unwrap()).is_none());
        assert!(p
            .clip(first["shots"][0]["clip"].as_str().unwrap())
            .is_none());
        assert_eq!(find(&p, &json!("voice")).unwrap().start, 300);
    }

    #[test]
    fn same_moment_stays_hard_and_smoothing_is_queued_only_for_slow_shots() {
        let mut p = fixture();
        let args = json!({"cut_in":1,"shots":[{"media":"m1","source_in":10,"smooth":true},{"media":"m1","source_in":14,"at":15,"speed":1,"smooth":true}]});
        let mut smooth = Vec::new();
        let result = operation(&mut p, args.as_object().unwrap(), &mut smooth).unwrap();
        assert_eq!(json!(smooth), json!([result["shots"][0]["clip"]]));
        let a = p.clip(&smooth[0]).unwrap();
        let b = p
            .clip(result["shots"][1]["clip"].as_str().unwrap())
            .unwrap();
        assert_eq!(a.track, b.track);
        assert_eq!(a.end(), b.start);
    }

    #[test]
    fn rejects_invalid_numbers_missing_shots_and_source_overruns() {
        let mut p = fixture();
        assert_eq!(
            apply(&mut p, json!({"cut_in":2,"shots":[{"media":"m1"}]})).unwrap_err(),
            "cut_in is 1 to 1"
        );
        assert_eq!(
            apply(&mut p, json!({"cut_in":1})).unwrap_err(),
            "arguments: missing field `shots`"
        );
        assert_eq!(
            apply(
                &mut p,
                json!({"cut_in":1,"shots":[{"media":"m1","source_in":597}]})
            )
            .unwrap_err(),
            "shot 1: m1 runs out at 600.00 s; from 597.00 s at 0.8× this shot needs 8.00 s of it"
        );
    }

    #[test]
    fn refuses_a_future_moment_but_places_an_earlier_one() {
        let mut p = fixture();
        for (kind, track) in [("video", "v1"), ("audio", "a4")] {
            p.clips.push(clip_from(json!({"id":if kind=="video"{"case2"}else{"sound"},"track":track,"start":3000,"duration":1800,"type":kind,"media":"m1","source_in":200}),"").unwrap());
        }
        p.script.as_mut().unwrap().blocks.push(serde_json::from_value(json!({"kind":"footage","label":"Case 2","url":"","file":"case2","clip":"case2","media":"m1","start":200,"end":260})).unwrap());
        let mut args = shots();
        args["shots"][1]["source_in"] = json!(210);
        assert_eq!(apply(&mut p.clone(),args).unwrap_err(),"shot 2 (shot 2) shows Case 2, which only plays at 1:40: a cut-in shows what the video has reached (an earlier moment, a photo, a graphic), never what's still to come. Nothing placed");
        apply(&mut p, shots()).unwrap();
    }
}
