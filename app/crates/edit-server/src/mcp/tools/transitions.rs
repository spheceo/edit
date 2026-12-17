//! House transitions go on their own track. A dissolve borrows the incoming
//! shot's lead-in, leaving the cut and both sounds exactly where they were.
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
use super::common::{clip_from, clip_json};
use crate::mcp::registry::int_of;
use edit_core::{ClipContent, Project, TrackKind};
use serde_json::{json, Map, Value};

pub(super) fn place(project: &mut Project, args: &Map<String, Value>) -> Result<Value, String> {
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .ok_or("transition needs kind")?;
    if kind != "open" {
        if let Some(why) = crate::checks::transitions::refused(project, kind) {
            return Err(why);
        }
    }
    let at = if kind == "open" {
        0
    } else {
        args.get("at")
            .and_then(int_of)
            .filter(|n| *n >= 0)
            .ok_or("a transition needs at (the cut's frame)")?
    };
    let frames = args.get("frames").and_then(int_of).unwrap_or(12);
    let key = |frame: i64, value: f64, ease: &str| json!({"frame":frame,"value":value,"ease":ease});
    let ramp = |n: i64, x: f64, y: f64| json!([key(0, x, "linear"), key(n - 1, y, "linear")]);
    let peak = |mid: i64, n: i64, amount: f64| {
        json!([
            key(0, 0., "in"),
            key(mid, amount, "out"),
            key(n - 1, 0., "linear")
        ])
    };
    let (name, start, length, mut fields) = match kind {
        "drop" => (
            "Drop",
            at - 3,
            6,
            json!({"type":"adjustment","shake":{"preset":"vertical"}}),
        ),
        "flash" => (
            "Flash",
            at - 3,
            6,
            json!({"type":"solid","fill":[1,1,1,1],"keyframes":{"opacity":[key(0,1.,"out"),key(5,0.,"linear")]}}),
        ),
        "red_flash" => (
            "Red flash",
            at - 4,
            10,
            json!({"type":"solid","fill":[0.82,0.04,0.06,1],"keyframes":{"opacity":peak(4,10,0.85)}}),
        ),
        "dip" => {
            let n = frames.clamp(4, 60);
            (
                "Dip",
                at - n / 2,
                n,
                json!({"type":"solid","fill":[0,0,0,1],"keyframes":{"opacity":[key(0,0.,"in_out"),key(n/2,0.92,"in_out"),key(n-1,0.,"linear")]}}),
            )
        }
        "open" => {
            let n = ((project.fps() * 0.5).round() as i64).max(2);
            (
                "Opening dip",
                0,
                n,
                json!({"type":"solid","fill":[0,0,0,1],"keyframes":{"opacity":ramp(n,1.,0.)}}),
            )
        }
        "light_leak" => (
            "Light leak",
            at - 8,
            16,
            json!({"type":"adjustment","grade":{"temperature":0.25},"keyframes":{"leak":peak(8,16,3.2),"leak_x":ramp(16,-0.9,0.6),"exposure":peak(8,16,0.7)}}),
        ),
        "burn" => (
            "Bridge flash",
            at - 6,
            12,
            json!({"type":"adjustment","grade":{"temperature":0.35},"keyframes":{"leak":peak(6,12,1.2),"leak_x":ramp(12,-0.5,0.5),"exposure":peak(6,12,2.6)}}),
        ),
        "dissolve" => {
            let (clip, source_in, speed) = project
                .tracks
                .iter()
                .rev()
                .filter(|t| !t.hidden)
                .find_map(|t| {
                    project.clips.iter().find_map(|c| match &c.content {
                        ClipContent::Video {
                            source_in, speed, ..
                        } if c.track == t.id && c.start == at => Some((c, *source_in, *speed)),
                        _ => None,
                    })
                })
                .ok_or_else(|| format!("no shot starts at frame {at} to dissolve into"))?;
            if !project.clips.iter().any(|c| {
                matches!(c.content, ClipContent::Video { .. })
                    && c.start < at
                    && c.start + c.duration >= at
            }) {
                return Err(format!("nothing plays before frame {at} to dissolve from"));
            }
            let n = frames
                .min(at)
                .min((source_in / speed * project.fps()).floor() as i64);
            if n < 4 {
                return Err(format!(
                    "the shot at {at} has too little lead-in to dissolve"
                ));
            }
            let mut value = clip_json(clip);
            if let Some(map) = value.as_object_mut() {
                map.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "type" | "media" | "speed" | "transform" | "opacity" | "crop" | "frame"
                    )
                });
                map.insert(
                    "source_in".into(),
                    json!((source_in - n as f64 / project.fps() * speed).max(0.)),
                );
                map.insert("fade_in".into(), json!(n));
                map.insert("name".into(), json!(format!("Dissolve · {}", clip.id)));
            }
            ("", at - n, n, value)
        }
        _ => return Err(format!("unknown transition {kind}")),
    };
    let id = project.fresh_id("c");
    let track = project.add_track(TrackKind::Video);
    let map = fields.as_object_mut().ok_or("missing transition fields")?;
    if !name.is_empty() {
        map.insert("name".into(), json!(name));
    }
    map.insert("track".into(), json!(track));
    map.insert("id".into(), json!(id));
    map.insert("start".into(), json!(start.max(0)));
    map.insert("duration".into(), json!(length + start.min(0)));
    project.clips.push(clip_from(fields, "transition: ")?);
    Ok(json!(id))
}
