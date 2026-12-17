//! The channel's film treatments, annotations, quotations and call waveform.
//! All sizes are relative to the 1080p design; points use centred project pixels.
#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
use super::{clip_from, clip_json, int_of};
use edit_core::{ClipContent, Project, TrackKind};
use serde_json::{json, Map, Value};

type Args = Map<String, Value>;
fn words(v: Option<&Value>) -> Option<&str> {
    v?.as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn point(v: Option<&Value>, what: &str) -> Result<[f64; 2], String> {
    v.and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or_else(|| {
            format!("{what} is [x, y] in project pixels from the frame's centre (y down)")
        })
}
fn add(p: &mut Project, made: &mut Vec<String>, mut fields: Value) -> Result<(), String> {
    let id = p.fresh_id("c");
    let map = fields.as_object_mut().ok_or("missing clip fields")?;
    map.insert("track".into(), json!(p.add_track(TrackKind::Video)));
    map.insert("id".into(), json!(id));
    p.clips.push(clip_from(fields, "look: ")?);
    made.push(id);
    Ok(())
}

fn film(
    p: &mut Project,
    made: &mut Vec<String>,
    start: i64,
    n: i64,
    light: bool,
    soft: bool,
    tag: Option<&str>,
) -> Result<(), String> {
    let (w, h) = (f64::from(p.settings.width), f64::from(p.settings.height));
    let k = h / 1080.;
    if soft {
        for side in [-1., 1.] {
            add(
                p,
                made,
                json!({"type":"adjustment","name":"Film look · soft edge","start":start,"duration":n,"fade_in":6,"fade_out":6,
 "blur":{"radius":9.*k,"x":0,"y":side*0.44*h,"width":w,"height":0.14*h,"feather":0.12*h,"shape":"rect"}}),
            )?;
        }
    }
    let grade = if light {
        json!({"contrast":0.04,"saturation":-0.15,"vignette":0.45,"grain":0.35,"scanlines":0.2,"fade":0.12})
    } else {
        json!({"contrast":0.06,"saturation":-0.28,"vignette":0.62,"grain":0.55,"scanlines":0.35,"fade":0.22})
    };
    add(
        p,
        made,
        json!({"type":"adjustment","name":"Film look","start":start,"duration":n,"fade_in":6,"fade_out":6,"grade":grade}),
    )?;
    if let Some(tag) = tag {
        let shown = format!(
            "[{}]",
            tag.trim_start_matches('[')
                .trim_end_matches(']')
                .to_uppercase()
        );
        let style = json!({"font":"Geist Mono","weight":500,"size":22.*k,"color":[1,1,1,0.92],"align":"left","glow":{"enabled":true,"color":null,"radius":12.*k,"strength":0.35}});
        let width = crate::languages::width_of(
            &shown,
            &serde_json::from_value(style.clone()).map_err(|e| e.to_string())?,
        );
        add(
            p,
            made,
            json!({"type":"text","name":"Film look · tag","text":shown,"start":start,"duration":n,"fade_in":8,"fade_out":8,"style":style,"transform":{"x":-0.455*w+width/2.,"y":0.425*h-13.2*k}}),
        )?;
    }
    Ok(())
}

pub(super) fn place(p: &mut Project, op: &str, args: &Args) -> Result<Value, String> {
    let start = args
        .get("start")
        .and_then(int_of)
        .ok_or_else(|| format!("{op} needs start (frames)"))?;
    let end = args
        .get("end")
        .and_then(int_of)
        .or_else(|| start.checked_add(int_of(args.get("duration")?)?))
        .ok_or_else(|| format!("{op} needs end or duration (frames)"))?;
    let start = start.max(0);
    let n = end.saturating_sub(start);
    let least = if op == "film_look" { 15 } else { 30 };
    if n < least {
        return Err(format!("{op} needs at least {least} frames"));
    }
    let (w, h) = (f64::from(p.settings.width), f64::from(p.settings.height));
    let k = h / 1080.;
    let fps = p.fps();
    let mut made = Vec::new();
    match op {
        "film_look" => film(
            p,
            &mut made,
            start,
            n,
            words(args.get("strength")) == Some("light"),
            args.get("soft_edges") == Some(&Value::Bool(true)),
            words(args.get("tag")),
        )?,
        "red_quote" => {
            let [x, y] = point(args.get("face"), "face")?;
            let mut quotes = args
                .get("lines")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| words(Some(v)))
                .collect::<Vec<_>>();
            if quotes.is_empty() {
                quotes.extend(words(args.get("text")));
            }
            if quotes.is_empty() || quotes.len() > 3 {
                return Err("red_quote needs text or lines (2–3 of them)".into());
            }
            add(
                p,
                &mut made,
                json!({"type":"adjustment","name":"Red quote · light on them","start":start,"duration":n,"fade_in":10,"fade_out":10,"grade":{"exposure":-0.35,"saturation":-0.7,"vignette":0.85,"vignette_x":x,"vignette_y":y,"vignette_size":0.55,"vignette_aspect":0.8,"focus_exposure":0.35}}),
            )?;
            let side = if x > 0. { -1. } else { 1. };
            let [left, top] = if args.get("at").is_some_and(Value::is_array) {
                point(args.get("at"), "at")?
            } else {
                [
                    (x + side * 0.12 * w).clamp(-0.3 * w, 0.3 * w),
                    (y - 0.2 * h).max(-0.32 * h),
                ]
            };
            let size = if quotes.len() > 1 { 52. } else { 60. } * k;
            for (i, line) in quotes.iter().enumerate() {
                let at = args
                    .get("line_at")
                    .and_then(|lines| lines.get(i))
                    .and_then(int_of)
                    .unwrap_or_else(|| {
                        start.saturating_add((i as i64) * (fps * 0.8).round() as i64)
                    })
                    .clamp(start, end - 10);
                let mut style = json!({"font":"Geist","weight":600,"size":size,"color":[1,0.09,0.09,1],"line_height":1.15,"align":"center","max_width":0.62*w,"glow":{"enabled":true,"color":null,"radius":30.*k,"strength":0.9}});
                if i + 1 == quotes.len() {
                    style.as_object_mut().ok_or("missing style")?.insert("leader".into(),json!({"x":x+side*40.*k,"y":y-70.*k,"width":3.*k,"color":[1,0.09,0.09,1],"attach":"nearest","draw":8,"fade":8}));
                }
                let shown = format!("“{}”", line.trim_matches(['"', '“', '”']));
                add(
                    p,
                    &mut made,
                    json!({"type":"text","name":"Red quote","text":shown,"start":at,"duration":end-at,"fade_out":10,"style":style,"transform":{"x":left,"y":top+i as f64*size*1.6},"animation":{"preset":"rise","duration":12,"stagger":1}}),
                )?;
            }
        }
        "annotate" => {
            let notes = args
                .get("notes")
                .and_then(Value::as_array)
                .filter(|a| (1..=5).contains(&a.len()))
                .ok_or("annotate needs 1 to 5 notes of {text, at, point}")?;
            if args.get("look") != Some(&Value::Bool(false)) {
                film(p, &mut made, start, n, true, false, words(args.get("tag")))?;
            }
            for (i, note) in notes.iter().enumerate() {
                let text = words(note.get("text")).ok_or("annotate note needs text")?;
                let [x, y] = point(note.get("point"), "point")?;
                let at = note
                    .get("at")
                    .and_then(int_of)
                    .unwrap_or_else(|| start.saturating_add(i as i64 * fps.round() as i64))
                    .clamp(start, end - 10);
                let side = if x >= 0. { 1. } else { -1. };
                let dy = if i % 2 == 0 { -0.17 } else { 0.17 };
                let [left, top] = if note.get("from").is_some_and(Value::is_array) {
                    point(note.get("from"), "from")?
                } else {
                    [
                        (x + side * 0.17 * w).clamp(-0.38 * w, 0.38 * w),
                        (y + dy * h).clamp(-0.38 * h, 0.38 * h),
                    ]
                };
                add(
                    p,
                    &mut made,
                    json!({"type":"text","name":format!("Annotation · {text}"),"text":text,"start":at,"duration":end-at,"fade_out":10,"style":{"font":"Reenie Beanie","weight":400,"size":112.*k,"color":[0.9,0.06,0.1,1],"glow":{"enabled":false},"leader":{"x":x,"y":y,"width":3.5*k,"color":[0.9,0.06,0.1,1],"attach":"nearest","draw":12,"fade":6}},"transform":{"x":left,"y":top,"rotation":side * -3.},"animation":{"preset":"typewriter","duration":1,"stagger":2}}),
                )?;
                super::super::edit::add_timeline_marker(p, at, "annotation", text);
            }
        }
        "call" => {
            let color = if words(args.get("color")) == Some("red") {
                [1., 0.08, 0.08, 1.]
            } else {
                [0.1, 0.72, 1., 1.]
            };
            add(
                p,
                &mut made,
                json!({"type":"adjustment","name":"Call · darkened","start":start,"duration":n,"fade_in":10,"fade_out":10,"grade":{"exposure":-1.1,"saturation":-0.55,"vignette":0.75,"temperature":-0.15}}),
            )?;
            add(
                p,
                &mut made,
                json!({"type":"waveform","name":"Call · waveform","start":start,"duration":n,"fade_in":8,"fade_out":8,"style":{"kind":"line","color":color,"strands":2,"width":0.62*w,"height":0.16*h,"window":1.6,"gain":1,"glow":{"enabled":true,"color":null,"radius":26.*k,"strength":0.85}},"transform":{"x":0,"y": -0.12*h}}),
            )?;
            let mut lines = Vec::new();
            for clip in &mut p.clips {
                if !matches!(clip.content, ClipContent::Text { .. })
                    || !(start..end).contains(&clip.start)
                {
                    continue;
                }
                if !clip
                    .name
                    .as_deref()
                    .is_some_and(|s| s.starts_with("Subtitle"))
                    && !p.tracks.iter().any(|t| t.id == clip.track && t.subtitles)
                {
                    continue;
                }
                let mut value = clip_json(clip);
                super::super::project::merge_clip(
                    &mut value,
                    &json!({"name":"Call words","style":{"font":"Montserrat","weight":600,"size":54.*k,"color":[1,1,1,1],"label":null,"background":null,"glow":{"enabled":true,"color":[0,0,0,1],"radius":30.*k,"strength":0.8},"max_width":0.7*w},"transform":{"x":0,"y":0.02*h},"animation":{"preset":"words","duration":1,"stagger":2}}),
                );
                *clip = clip_from(value, "call: ")?;
                lines.push(clip.id.clone());
            }
            return Ok(json!({"clips":made,"call_words":lines}));
        }
        _ => return Err(format!("unknown look {op}")),
    }
    Ok(json!({"clips":made}))
}

// In the current board layout all photos share one straight drift, so two
// linear keys describe the complete path, including a late label's entry.
pub(super) fn board(
    p: &mut Project,
    args: &Args,
    shutter: Option<&(String, f64)>,
) -> Result<Value, String> {
    let start = args
        .get("start")
        .and_then(int_of)
        .ok_or("evidence_board needs start (frames)")?
        .max(0);
    let items = args
        .get("items")
        .and_then(Value::as_array)
        .filter(|a| (1..=4).contains(&a.len()))
        .ok_or("evidence_board needs items: 1 to 4 photos")?;
    let mut times: Vec<i64> = Vec::new();
    let mut total = 0;
    if items
        .iter()
        .any(|item| item.get("at").is_some_and(|v| !v.is_null()))
    {
        for item in items {
            let t = item
                .get("at")
                .and_then(int_of)
                .ok_or("every item needs at when one has it")?
                .saturating_sub(start);
            if t < 0 || times.last().is_some_and(|last| t.saturating_sub(*last) < 4) {
                return Err(
                    "photo times must start on the board and increase by at least 4 frames".into(),
                );
            }
            times.push(t);
        }
        let last = times.last().copied().unwrap_or_default();
        total = args
            .get("end")
            .and_then(int_of)
            .map(|n| n.saturating_sub(start))
            .or_else(|| args.get("duration").and_then(int_of))
            .unwrap_or_else(|| last.saturating_add(45));
        if total <= last {
            return Err("evidence_board: end must come after the last photo's at".into());
        }
    } else {
        let pan = args.get("pan").and_then(int_of).unwrap_or(30).clamp(8, 60);
        for (i, item) in items.iter().enumerate() {
            let hold = item
                .get("frames")
                .and_then(int_of)
                .unwrap_or(75)
                .clamp(4, 600);
            times.push(total + hold / 2);
            total += hold;
            if i + 1 < items.len() {
                total += item.get("pan").and_then(int_of).unwrap_or(pan).clamp(6, 60);
            }
        }
    }
    let end = start.checked_add(total).ok_or("board too long")?;
    let (w, h) = (f64::from(p.settings.width), f64::from(p.settings.height));
    let k = h / 1080.;
    let y_at = |y: f64, t: i64| y + k * (total as f64 * 0.5 - t as f64);
    let axis = |a: f64, b: f64, n: i64| json!([{"frame":0,"value":a,"ease":"linear"},{"frame":n,"value":b,"ease":"linear"}]);
    let keys = |x: f64, y: f64, from: i64| json!({"x":axis(x,x,total-from),"y":axis(y_at(y,from),y_at(y,total),total-from)});
    let mut made = Vec::new();
    add(
        p,
        &mut made,
        json!({"type":"solid","name":"Evidence board · paper","start":start,"duration":total,"fill":[0.93,0.93,0.915,1]}),
    )?;
    let mut labels = Vec::new();
    let mut previous = 0;
    p.markers
        .retain(|m| m.name != "board photo" || !(start..end).contains(&m.frame));
    for (i, (item, &at)) in items.iter().zip(&times).enumerate() {
        let id = words(item.get("media")).ok_or("photo needs a media id")?;
        let media = p.media(id).ok_or_else(|| format!("no media {id}"))?;
        let mw = f64::from(media.width.max(1));
        let mh = f64::from(media.height.max(1));
        let fit = (w / mw).min(h / mh);
        let x = if i % 2 == 0 && i + 1 == items.len() {
            0.
        } else if i % 2 == 0 {
            -0.235 * w
        } else {
            0.235 * w
        };
        let y = if items.len() <= 2 {
            0.04 * h
        } else if i < 2 {
            -0.17 * h
        } else {
            0.25 * h
        };
        let scale = ((if items.len() <= 2 { 0.5 } else { 0.33 }) * h / (mh * fit))
            .min((if items.len() == 1 { 0.62 } else { 0.42 }) * w / (mw * fit));
        let from = (at - 20).max(0);
        add(
            p,
            &mut made,
            json!({"type":"video","name":format!("Evidence board · photo {}",i+1),"media":id,"source_in":0,"start":start+from,"duration":total-from,"fade_in":if from>0{10}else{0},"transform":{"x":x,"y":y_at(y,from),"scale":scale},"frame":{"width":12.*k,"shadow":0.5},"keyframes":keys(x,y,from)}),
        )?;
        let label = words(item.get("label")).unwrap_or_default();
        super::super::edit::add_timeline_marker(p, start + at, "board photo", label);
        if !label.is_empty() {
            let from = at - ((at - previous) / 3).min(12);
            let y = y + mh * fit * scale / 2. + 0.045 * h;
            labels.push(json!({"type":"text","name":format!("Evidence board · note {}",i+1),"start":start+from,"duration":total-from,"text":label,"style":{"font":"Reenie Beanie","weight":400,"size":128.*k,"color":[0.8,0.07,0.15,1],"glow":{"enabled":false}},"transform":{"x":x,"y":y_at(y,from),"rotation":-4},"animation":{"preset":"typewriter","stagger":2,"duration":1},"keyframes":keys(x,y,from)}));
        }
        previous = at;
    }
    for label in labels {
        add(p, &mut made, label)?;
    }
    if let Some(title) = words(args.get("title")) {
        let y = -0.42 * h;
        add(
            p,
            &mut made,
            json!({"type":"text","name":"Evidence board · title","start":start,"duration":total,"text":title,"style":{"font":"Reenie Beanie","weight":400,"size":170.*k,"color":[0.12,0.12,0.14,1],"glow":{"enabled":false}},"transform":{"x":0,"y":y_at(y,0),"rotation":-2},"animation":{"preset":"typewriter","stagger":2,"duration":1},"keyframes":keys(0.,y,0)}),
        )?;
    }
    add(
        p,
        &mut made,
        json!({"type":"adjustment","name":"Evidence board · vignette","start":start,"duration":total,"fade_in":12,"fade_out":12,"grade":{"vignette":0.38}}),
    )?;
    if args.get("illustrative") == Some(&Value::Bool(true)) {
        add(
            p,
            &mut made,
            json!({"type":"text","name":"Evidence board · illustrative","start":start,"duration":total,"text":"Illustrative images","style":{"size":30.*k,"weight":500,"color":[1,1,1,1],"glow":{"enabled":false},"background":{"opacity":0.45,"pad_x":12.*k,"pad_y":6.*k}},"transform":{"x":0.5*w-190.*k,"y":0.5*h-50.*k}}),
        )?;
    }
    let centred = times.iter().map(|t| start + t).collect::<Vec<_>>();
    let mut shutters = Vec::new();
    if let Some((id, db)) = shutter.filter(|_| args.get("shutters") != Some(&Value::Bool(false))) {
        let fps = p.fps();
        let hit = (0.085 * fps).round() as i64;
        let length = p.media(id).map_or(6, |m| (m.duration * fps).floor() as i64);
        let name = "Evidence board · shutter";
        p.clips.retain(|c| {
            c.name.as_deref() != Some(name) || !(start..end).contains(&(c.start + hit))
        });
        for &at in &centred {
            if p.clips.iter().any(|c| {
                let ClipContent::Audio {
                    media,
                    source_in,
                    speed,
                    ..
                } = &c.content
                else {
                    return false;
                };
                let Some(m) = p.media(media) else {
                    return false;
                };
                if !m.name.to_lowercase().contains("shutter")
                    && !c
                        .name
                        .as_deref()
                        .is_some_and(|s| s.to_lowercase().contains("shutter"))
                {
                    return false;
                }
                let own = m
                    .markers
                    .iter()
                    .find(|m| m.name == crate::library::HIT)
                    .map_or(*source_in, |m| m.time);
                (c.start + ((own - source_in) / speed.max(0.05) * fps).round() as i64).abs_diff(at)
                    <= 8
            }) {
                continue;
            }
            let from = (at - hit).max(0);
            let skip = (hit - at).max(0);
            let frames = length - skip;
            if frames < 1 {
                continue;
            }
            let track =
                super::super::project::free_track_from(p, TrackKind::Audio, 1, from, from + frames);
            let cid = p.fresh_id("c");
            p.clips.push(clip_from(json!({"id":cid,"track":track,"start":from,"duration":frames,"color":"yellow","name":name,"fade_in":1,"fade_out":frames.min(2),"type":"audio","media":id,"source_in":skip as f64/fps,"speed":1,"volume_db":db}),"board shutter: ")?);
            shutters.push(at);
        }
    }
    Ok(json!({"clips":made,"end":end,"centred":centred,"shutters":shutters}))
}

pub(super) fn shutter(app: &crate::App, p: &mut Project) -> Result<(String, f64), String> {
    let path = super::super::media::sound_path(app, "shutter.wav")?;
    let file = path.to_string_lossy().into_owned();
    let id = if let Some(existing) = p.media.iter().find(|m| m.path == file) {
        existing.id.clone()
    } else {
        let probe = edit_engine::media::probe(&path)?;
        let id = p.fresh_id("m");
        p.media.push(serde_json::from_value(json!({"id":id,"path":file,"kind":"audio","name":"shutter.wav","duration":probe.duration,"has_audio":true,"markers":[{"name":crate::library::HIT,"time":0.085}]})).map_err(|e|e.to_string())?);
        id
    };
    let db = super::super::footage::footage_loudness(p)
        .and_then(|speech| {
            super::super::footage::levels(&path, 0., 1.)
                .map(|(own, _)| (speech - 8. - own).clamp(-40., 6.))
        })
        .unwrap_or(-14.);
    Ok((id, db))
}
