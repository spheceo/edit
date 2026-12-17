//! A script and the project made from it follow each other by clip origin.
//! Keep the comparison point for both clocks. A re-cut replacing most of
//! either side disconnects the link instead of wiping the other side.
use super::{
    store,
    tidy::{num, whole},
    versions,
};
use crate::{script_handoff, script_layout, App};
use edit_core::{Clip, ClipContent, Project, ScriptBlock, TrackKind};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

fn origin(block: &ScriptBlock) -> Option<&str> {
    match block {
        ScriptBlock::Narration { origin, .. } | ScriptBlock::Footage { origin, .. } => {
            origin.as_deref()
        }
    }
}
fn card(block: &ScriptBlock) -> Option<&str> {
    match block {
        ScriptBlock::Narration { clip, .. } | ScriptBlock::Footage { clip, .. } => clip.as_deref(),
    }
}
fn blocks(p: &Project) -> &[ScriptBlock] {
    p.script.as_ref().map_or(&[], |s| s.blocks.as_slice())
}
fn script_id(p: &Project) -> Option<&str> {
    crate::project_script::script_of_source(p.script.as_ref()?.source.as_deref()?)
}

fn comments(p: &mut Project, script: &Value) -> bool {
    let Some(body) = p.script.as_mut() else {
        return false;
    };
    let mut changed = false;
    for clip in store::clips(script) {
        let id = store::text(clip, "id");
        let Some(home) = body
            .blocks
            .iter()
            .position(|b| origin(b) == Some(id) && matches!(b, ScriptBlock::Narration { .. }))
            .or_else(|| body.blocks.iter().position(|b| origin(b) == Some(id)))
        else {
            continue;
        };
        let wanted = script_handoff::comments_of(clip);
        for (i, b) in body
            .blocks
            .iter_mut()
            .enumerate()
            .filter(|(_, b)| origin(b) == Some(id))
        {
            let (notes, said) = match b {
                ScriptBlock::Narration {
                    notes, comments, ..
                }
                | ScriptBlock::Footage {
                    notes, comments, ..
                } => (notes, comments),
            };
            let n = notes.len();
            notes.retain(|note| !wanted.iter().any(|comment| comment.text == note.trim()));
            let now = if i == home {
                wanted.clone()
            } else {
                Vec::new()
            };
            changed |= *said != now || notes.len() != n;
            *said = now;
        }
    }
    changed
}

// A cloud pull or a temporary lease conflict can leave a remote note
// behind. Refresh comments without moving any clips before an agent reads.
pub(crate) fn catch_up_comments(app: &App, project: &str) {
    if app.store.unavailable(project).is_some() {
        return;
    }
    let Some(live) = app.store.get(project) else {
        return;
    };
    let Some(id) = script_id(&live.project) else {
        return;
    };
    let Ok(dir) = store::script_dir(&super::data_of(app), id) else {
        return;
    };
    let gate = app.script.save_lock(&dir);
    let _held = gate.lock();
    let Ok(script) = app.script.read_for(app, &super::data_of(app), id) else {
        return;
    };
    let Some(link) = script.get("edit") else {
        return;
    };
    if link.get("outOfStep").is_some() || store::text(link, "project") != project {
        return;
    }
    if !comments(&mut (*live.project).clone(), &script) {
        return;
    }
    if let Err(e) = app.store.update(project, "script", |p| {
        if script_id(p) != Some(id) {
            return Err("The project changed scripts.".to_owned());
        }
        comments(p, &script);
        Ok(())
    }) {
        crate::diag::warn("script", &e);
    }
}

fn timing(clip: &Clip) -> Option<(f64, f64)> {
    match clip.content {
        ClipContent::Video {
            source_in, speed, ..
        }
        | ClipContent::Audio {
            source_in, speed, ..
        } if speed > 0. => Some((source_in, speed)),
        _ => None,
    }
}
fn source(p: &Project, media: &str) -> String {
    crate::captions_core::sound_source_id(p, media)
}
fn run<'a>(p: &'a Project, block: &ScriptBlock) -> Vec<&'a Clip> {
    let ScriptBlock::Footage {
        media,
        start,
        end,
        media_start,
        ..
    } = block
    else {
        return vec![];
    };
    let others = blocks(p)
        .iter()
        .filter(|b| !std::ptr::eq(*b, block))
        .filter_map(card)
        .collect::<HashSet<_>>();
    let links = others
        .iter()
        .filter_map(|id| p.clip(id)?.link.as_deref())
        .collect::<HashSet<_>>();
    let other = |c: &Clip| {
        others.contains(c.id.as_str()) || c.link.as_deref().is_some_and(|l| links.contains(l))
    };
    let lead = card(block).and_then(|id| p.clip(id)).and_then(|c| {
        if timing(c).is_some() {
            Some(c)
        } else {
            p.clips.iter().find(|s| {
                c.link.is_some()
                    && s.link == c.link
                    && matches!(s.content, ClipContent::Audio { .. })
            })
        }
    });
    let Some(file) = lead.and_then(Clip::media_id).or(media.as_deref()) else {
        return vec![];
    };
    let base = source(p, file);
    let mut pieces = p
        .clips
        .iter()
        .filter(|c| {
            let Some((at, speed)) = timing(c) else {
                return false;
            };
            if !c.media_id().is_some_and(|id| source(p, id) == base) {
                return false;
            }
            if let Some(first) = lead {
                return c.track == first.track && (c.id == first.id || c.start >= first.end());
            }
            let sound = p
                .media(file)
                .is_some_and(|m| m.kind == edit_core::MediaKind::Audio);
            let from = at + media_start.unwrap_or_default();
            !other(c)
                && matches!(c.content, ClipContent::Audio { .. }) == sound
                && from + c.duration as f64 * speed / p.fps() > start - 0.5
                && from < end + 0.5
        })
        .collect::<Vec<_>>();
    pieces.sort_by_key(|c| c.start);
    if lead.is_some() {
        if let Some(i) = pieces.windows(2).position(|pair| match pair {
            [a, b] => {
                other(b) || b.start > a.end() + 1 || timing(b).map(|t| t.0) < timing(a).map(|t| t.0)
            }
            _ => false,
        }) {
            pieces.truncate(i + 1);
        }
    }
    pieces
}

fn side(p: &Project, id: &str) -> Option<Value> {
    let mut own = blocks(p).iter().filter(|b| origin(b) == Some(id));
    let first = own.next()?;
    if let ScriptBlock::Narration { text, .. } = first {
        return Some(json!({"head":0,"tail":0,"text":text.trim()}));
    }
    let last = own.next_back();
    let offset = |b: &ScriptBlock| match b {
        ScriptBlock::Footage { media_start, .. } => media_start.unwrap_or_default(),
        _ => 0.,
    };
    let pieces = run(p, first);
    let head = pieces
        .iter()
        .filter_map(|c| timing(c).map(|t| t.0))
        .reduce(f64::min)?
        + offset(first);
    let tails = last.map(|b| run(p, b)).unwrap_or(pieces);
    let tail = tails
        .iter()
        .filter_map(|c| {
            let (at, speed) = timing(c)?;
            Some(at + c.duration as f64 * speed / p.fps())
        })
        .reduce(f64::max)?
        + offset(last.unwrap_or(first));
    Some(json!({"head":head,"tail":tail,"text":null}))
}

fn clip_state(c: &Value) -> Value {
    let narr = store::is_cut_in(c);
    json!({"id":c.get("id"),"cutIn":narr,"startMs":c.get("startMs"),"endMs":c.get("endMs"),"narration":narr.then(||store::text(c,"narration").trim())})
}
fn baseline(id: &str, script: &Value, p: Option<&Project>) -> Value {
    let clips = store::clips(script)
        .iter()
        .map(|c| {
            let mut state = clip_state(c);
            if let Some(edit) = p.and_then(|p| side(p, store::text(c, "id"))) {
                store::object(&mut state).insert("edit".into(), edit);
            }
            state
        })
        .collect::<Vec<_>>();
    json!({"project":id,"clips":clips})
}

pub(crate) fn link(app: &App, id: &str, project: &str, given: &Value) {
    if app.store.unavailable(project).is_some() {
        return;
    }
    let Ok(dir) = store::script_dir(&super::data_of(app), id) else {
        return;
    };
    let gate = app.script.save_lock(&dir);
    let _held = gate.lock();
    let Ok(current) = app.script.read_for(app, &super::data_of(app), id) else {
        return;
    };
    if current.get("revision") != given.get("revision")
        || current.get("channel") != given.get("channel")
        || store::clips(&current) != store::clips(given)
    {
        crate::diag::warn(
            "script",
            "The script changed during handoff. The new edit keeps what it imported.",
        );
        return;
    }
    let link = baseline(project, given, None);
    if let Err(error) = app.script.update(
        &dir,
        |s| {
            store::object(s).insert("edit".into(), link);
        },
        true,
    ) {
        crate::diag::warn("script", &error.message);
    }
}

fn unchanged(c: &Value, kept: &Value) -> bool {
    store::is_cut_in(c) == store::truthy(kept.get("cutIn"))
        && num(c, "startMs") == num(kept, "startMs")
        && num(c, "endMs") == num(kept, "endMs")
        && (!store::is_cut_in(c)
            || store::text(c, "narration").trim() == store::text(kept, "narration"))
}

// Never replay a trim after the project write succeeded but the script's
// comparison point failed to save. A simultaneous change to the same origin
// pauses propagation instead of applying the same delta twice.
fn ensure_unchanged(c: &Value, kept: &Value) -> Result<(), String> {
    if unchanged(c, kept) {
        Ok(())
    } else {
        Err("The same clip changed in both the script and its edit. Both cuts were kept.".into())
    }
}

fn from_edit(p: &Project, script: &Value, link: &Value) -> Result<Vec<Value>, String> {
    let mut clips = store::clips(script).to_vec();
    // Insertions and removals preserve relative order. A reorder or a
    // changed block type needs a fresh layout, never a partial overwrite.
    let expected = store::clips(link)
        .iter()
        .filter(|old| clips.iter().any(|c| c.get("id") == old.get("id")))
        .map(|old| (store::text(old, "id"), store::truthy(old.get("cutIn"))));
    let actual = clips
        .iter()
        .filter(|c| {
            store::clips(link)
                .iter()
                .any(|old| old.get("id") == c.get("id"))
        })
        .map(|c| (store::text(c, "id"), store::is_cut_in(c)));
    if !expected.eq(actual) {
        return Err("The script reordered or replaced blocks. The edit keeps its cut.".into());
    }
    let mut gone = HashSet::new();
    let words = std::sync::OnceLock::new();
    for kept in store::clips(link) {
        let id = store::text(kept, "id");
        let Some(prior) = kept.get("edit") else {
            continue;
        };
        let Some(c) = clips.iter_mut().find(|c| store::text(c, "id") == id) else {
            if side(p, id).is_some_and(|now| {
                now.get("text") != prior.get("text")
                    || (num(&now, "head") - num(prior, "head")).abs() >= 0.5 / p.fps()
                    || (num(&now, "tail") - num(prior, "tail")).abs() >= 0.5 / p.fps()
            }) {
                return Err("A clip removed from the script was edited on the timeline. Both cuts were kept.".into());
            }
            continue;
        };
        let Some(now) = side(p, id) else {
            ensure_unchanged(c, kept)?;
            gone.insert(id);
            continue;
        };
        if store::is_cut_in(c) {
            if let Some(text) = now
                .get("text")
                .filter(|v| v.is_string() && Some(*v) != prior.get("text"))
            {
                ensure_unchanged(c, kept)?;
                store::object(c).insert("narration".into(), text.clone());
                if let Some(mut notes) = c.get("notes").and_then(Value::as_array).cloned() {
                    for note in &mut notes {
                        let Some(anchor) = note.get("anchor") else {
                            continue;
                        };
                        let quote = store::text(anchor, "quote");
                        let near = anchor
                            .get("start")
                            .and_then(Value::as_u64)
                            .and_then(|n| usize::try_from(n).ok())
                            .filter(|n| *n <= 200_000);
                        if let Some(anchor) = super::blocks::note_anchor(script, c, quote, near) {
                            store::object(note).insert("anchor".into(), anchor);
                        } else {
                            store::object(note).remove("anchor");
                        }
                    }
                    store::object(c).insert("notes".into(), Value::Array(notes));
                }
            }
        } else {
            let delta = |name| (num(&now, name) - num(prior, name)) * 1000.;
            let (head, tail) = (delta("head"), delta("tail"));
            if head.abs().max(tail.abs()) >= 500. / p.fps() {
                ensure_unchanged(c, kept)?;
                let old = super::tidy::Clip::of(c);
                let a = (num(c, "startMs") + head).round().max(0.);
                let b = (num(c, "endMs") + tail).round().max(a + 100.);
                store::object(c).insert("startMs".into(), whole(a));
                store::object(c).insert("endMs".into(), whole(b));
                if c.get("notes").is_some() {
                    let spoken = words.get_or_init(|| super::tidy::words_of(script));
                    let mut moved = super::tidy::Clip::of(c);
                    super::tidy::retime_notes(&old, &mut moved, spoken, spoken);
                    *c = moved.value();
                }
            }
        }
    }
    let before = clips.len();
    let cards = clips.iter().filter(|c| store::is_cut_in(c)).count();
    clips.retain(|c| !gone.contains(store::text(c, "id")));
    if (before >= 4 && clips.len() * 2 < before)
        || (cards >= 3 && !clips.iter().any(store::is_cut_in))
    {
        return Err(format!("The edit no longer holds most of its script ({} of {before} clips gone). The script keeps its cut.",before-clips.len()));
    }
    super::edits::check_clips(clips, num(script, "durationMs")).map_err(|e| e.message)
}

fn span(p: &Project, id: &str) -> Option<(i64, i64)> {
    let mut first = i64::MAX;
    let mut end = 0;
    for b in blocks(p).iter().filter(|b| origin(b) == Some(id)) {
        let mut clips = run(p, b);
        clips.extend(card(b).and_then(|id| p.clip(id)));
        if let ScriptBlock::Narration {
            voiceover: Some(id),
            ..
        } = b
        {
            clips.extend(p.clip(id));
        }
        for c in clips {
            first = first.min(c.start);
            end = end.max(c.end());
        }
    }
    (first < end).then_some((first, end))
}

// Count only the played frames, even when pauses were cut out or different
// pieces of the same range run at different speeds.
fn trim(p: &mut Project, id: &str, head: bool, seconds: f64) -> Result<(), String> {
    if seconds == 0. {
        return Ok(());
    }
    let mut own = blocks(p).iter().filter(|b| origin(b) == Some(id));
    let Some(b) = (if head { own.next() } else { own.next_back() }) else {
        return Err("The edit no longer has that footage edge.".into());
    };
    let pieces = run(p, b);
    let Some(edge) = (if head { pieces.first() } else { pieces.last() }) else {
        return Err("The edit no longer has that footage edge.".into());
    };
    let Some((at, speed)) = timing(edge) else {
        return Err("The edit no longer has that footage edge.".into());
    };
    let fps = p.fps();
    let out = at + edge.duration as f64 * speed / fps;
    let frame = if head { edge.start } else { edge.end() };
    if (head && seconds < 0.) || (!head && seconds > 0.) {
        let room = if head {
            at
        } else {
            edge.media_id()
                .and_then(|m| p.media(m))
                .map_or(0., |m| m.duration - out)
        };
        if seconds.abs() > room + 0.5 * speed / fps {
            return Err("The edit's footage is too short for the requested extension.".into());
        }
        let frames = (seconds.abs().min(room).max(0.) * fps / speed).round() as i64;
        let linked = p
            .clips
            .iter()
            .filter(|c| c.id == edge.id || (edge.link.is_some() && c.link == edge.link))
            .map(|c| c.id.clone())
            .collect();
        let empty = HashSet::new();
        if head {
            crate::word_cuts::insert_time(p, frame, frames, &empty, &linked);
        } else {
            crate::word_cuts::insert_time(p, frame, frames, &linked, &empty);
        }
    } else {
        let available: i64 = pieces.iter().map(|piece| piece.duration).sum();
        let mut frames = 0;
        for piece in pieces {
            let Some((start, pace)) = timing(piece) else {
                continue;
            };
            let duration = piece.duration as f64 * pace / fps;
            let remove = if head {
                at + seconds - start
            } else {
                start + duration - (out + seconds)
            };
            frames += (remove.clamp(0., duration) * fps / pace).round() as i64;
        }
        if frames >= available {
            return Err("That trim would remove the entire range.".into());
        }
        if frames > 0 {
            let (a, b) = if head {
                (frame, frame + frames)
            } else {
                (frame - frames, frame)
            };
            edit_core::remove_time(p, a, b);
        }
    }
    Ok(())
}

fn add(p: &mut Project, script: &Value, clip: &Value, after: Option<&str>) -> Result<(), String> {
    let id = store::text(clip, "id");
    let at = match after {
        Some(prev) => {
            span(p, prev)
                .ok_or("The preceding clip isn't placed in the edit.")?
                .1
        }
        None => 0,
    };
    if store::is_cut_in(clip) {
        let text = store::text(clip, "narration").trim();
        if !store::text(clip, "reuse").is_empty() {
            return Err("A new reused case needs a new edit.".into());
        }
        let card_id = script_layout::add_cut_in(p, text, at)?;
        let script = p.script.as_mut().ok_or("No script.")?;
        if let Some(ScriptBlock::Narration { origin, .. }) =
            script.blocks.iter_mut().find(|b| card(b) == Some(&card_id))
        {
            *origin = Some(id.to_owned());
            // Retain the added-card marker so narration recovery can identify it.
        }
        return Ok(());
    }
    let mut given = script.clone();
    let fields = store::object(&mut given);
    fields.insert("clips".into(), json!([clip]));
    fields.remove("reuses");
    let mut parsed = script_handoff::to_parsed(&given, &HashMap::new())?;
    if parsed.blocks.len() != 1 {
        return Err("Adding a range across recordings needs a new edit.".into());
    }
    let mut block = parsed.blocks.pop().ok_or("Missing footage.")?;
    let ScriptBlock::Footage {
        file,
        start,
        end,
        media,
        media_start,
        clip: made,
        ..
    } = &mut block
    else {
        return Err("No footage.".into());
    };
    let (source, offset) = blocks(p)
        .iter()
        .find_map(|one| match one {
            ScriptBlock::Footage {
                file: f,
                media: Some(m),
                media_start,
                ..
            } if f == file => Some((m.clone(), media_start.unwrap_or_default())),
            _ => None,
        })
        .ok_or("The edit doesn't have this recording.")?;
    let m = p.media(&source).ok_or("The recording is missing.")?;
    let from = *start - offset;
    if from < 0. || *end - offset > m.duration + 0.05 || m.kind != edit_core::MediaKind::Video {
        return Err("The added range isn't in the edit's media.".into());
    }
    let length = ((*end - *start) * p.fps()).round() as i64;
    let transform = script_layout::fill(p, m);
    let picture = script_layout::tracks_of(p, TrackKind::Video)
        .into_iter()
        .next()
        .ok_or("Missing video track.")?;
    let audio = script_layout::tracks_of(p, TrackKind::Audio)
        .into_iter()
        .next()
        .filter(|_| m.has_audio);
    let link = audio.as_ref().map(|_| p.fresh_id("l"));
    script_layout::insert_time(p, at, length);
    let picture_id = p.fresh_id("c");
    let video=script_layout::clip(json!({"id":picture_id,"track":picture,"start":at,"duration":length,"color":"blue","link":link,"type":"video","media":source,"source_in":from,"speed":1,"transform":transform})).ok_or("Invalid picture.")?;
    p.clips.push(video);
    if let Some(track) = audio {
        let sound=script_layout::clip(json!({"id":p.fresh_id("c"),"track":track,"start":at,"duration":length,"color":"blue","link":link,"type":"audio","media":source,"source_in":from,"speed":1})).ok_or("Invalid sound.")?;
        p.clips.push(sound);
    }
    *made = Some(picture_id);
    *media = Some(source);
    *media_start = Some(offset);
    let all = &mut p.script.as_mut().ok_or("Missing script.")?.blocks;
    let at = after
        .and_then(|a| all.iter().rposition(|b| origin(b) == Some(a)))
        .map_or(0, |i| i + 1);
    all.insert(at, block);
    Ok(())
}

fn from_script(p: &mut Project, script: &Value, link: &Value) -> Result<Narration, String> {
    let mut narration = Narration {
        project: p.id.clone(),
        revision: script.get("revision").cloned(),
        ..Default::default()
    };
    let now = store::clips(script);
    let mut gone = Vec::new();
    for old in store::clips(link) {
        let id = store::text(old, "id");
        if !now.iter().any(|c| store::text(c, "id") == id) {
            gone.push((span(p, id), id));
        }
    }
    gone.sort_unstable_by_key(|(span, _)| std::cmp::Reverse(*span));
    for (frame, id) in gone {
        if let Some((a, b)) = frame {
            edit_core::remove_time(p, a, b);
        }
        if let Some(s) = p.script.as_mut() {
            s.blocks.retain(|b| origin(b) != Some(id));
        }
    }
    let mut after = None;
    for c in now {
        let id = store::text(c, "id");
        let Some(old) = store::clips(link)
            .iter()
            .find(|one| store::text(one, "id") == id)
        else {
            add(p, script, c, after)?;
            if store::is_cut_in(c) {
                if let Some(card) = blocks(p)
                    .iter()
                    .find(|b| origin(b) == Some(id))
                    .and_then(card)
                {
                    narration.added.insert(card.to_owned());
                }
            }
            after = Some(id);
            continue;
        };
        after = Some(id);
        if store::is_cut_in(c) {
            let words = store::text(c, "narration").trim();
            if words == store::text(old, "narration") {
                continue;
            }
            let Some(ScriptBlock::Narration {
                clip,
                text,
                voiceover,
                ..
            }) = p
                .script
                .as_mut()
                .and_then(|s| s.blocks.iter_mut().find(|b| origin(b) == Some(id)))
            else {
                continue;
            };
            if voiceover.is_some() {
                narration.retakes.push((id.to_owned(), words.to_owned()));
            }
            *text = words.to_owned();
            let card = clip.clone();
            if let Some(link) = card.as_deref().and_then(|id| p.clip(id)?.link.clone()) {
                for piece in p
                    .clips
                    .iter_mut()
                    .filter(|c| c.link.as_ref() == Some(&link))
                {
                    if let ClipContent::Text { text, .. } = &mut piece.content {
                        *text = words.to_owned();
                    }
                }
            }
        } else {
            let head = (num(c, "startMs") - num(old, "startMs")) / 1000.;
            let tail = (num(c, "endMs") - num(old, "endMs")) / 1000.;
            if head == 0. && tail == 0. {
                continue;
            }
            trim(p, id, false, tail)?;
            trim(p, id, true, head)?;
            let mut own = p
                .script
                .iter_mut()
                .flat_map(|s| &mut s.blocks)
                .filter(|b| origin(b) == Some(id))
                .peekable();
            let mut first = true;
            while let Some(block) = own.next() {
                if let ScriptBlock::Footage {
                    start, end, label, ..
                } = block
                {
                    if first {
                        *start = (*start + head).max(0.);
                    }
                    if own.peek().is_none() {
                        *end = (*end + tail).max(*start);
                    }
                    *label = format!(
                        "{} - {}",
                        script_handoff::mmss(*start),
                        script_handoff::mmss(*end)
                    );
                    first = false;
                }
            }
        }
    }
    Ok(narration)
}

fn changed(script: &Value, link: &Value) -> bool {
    let now = store::clips(script);
    now.len() != store::clips(link).len()
        || now
            .iter()
            .zip(store::clips(link))
            .any(|(c, old)| c.get("id") != old.get("id") || !unchanged(c, old))
}

// Work on both snapshots under the script's save lock. A project event
// racing the read is detected inside the project's own write lock.
fn reconcile(app: &App, id: &str) -> Result<Option<Narration>, String> {
    let mut speech = Narration::default();
    let dir = store::script_dir(&super::data_of(app), id).map_err(|e| e.message)?;
    let gate = app.script.save_lock(&dir);
    let _held = gate.lock();
    let Ok(script) = app.script.read_for(app, &super::data_of(app), id) else {
        return Ok(Some(speech));
    };
    let Some(link) = script
        .get("edit")
        .filter(|x| x.get("outOfStep").is_none() && x.get("clips").is_some_and(Value::is_array))
    else {
        return Ok(Some(speech));
    };
    let project = store::text(link, "project");
    if !crate::store::valid_id(project)
        || app.store.unavailable(project).is_some()
        || store::text(&script, "status") != "ready"
    {
        return Ok(Some(speech));
    }
    if app.script.working(id) || app.project_scripts.working(project) {
        return Ok(None);
    }
    let Some(live) = app.store.get(project) else {
        return Ok(Some(speech));
    };
    if script_id(&live.project) != Some(id) {
        return Ok(Some(speech));
    }
    super::edits::check_clips(store::clips(&script).to_vec(), num(&script, "durationMs"))
        .map_err(|e| e.message)?;
    let mut project_rev = live.rev;
    let mut next = script.clone();
    let mut agreed = link.clone();
    let edited = changed(&script, link);
    let lost = store::clips(link)
        .iter()
        .filter(|old| {
            !store::clips(&script)
                .iter()
                .any(|c| c.get("id") == old.get("id"))
        })
        .count();
    let block = if edited && store::clips(link).len() >= 4 && lost * 2 > store::clips(link).len() {
        Some(format!(
            "The script was rebuilt ({lost} clips replaced). The edit keeps its cut."
        ))
    } else {
        match from_edit(&live.project, &script, link) {
            Ok(clips) => {
                store::object(&mut next).insert("clips".into(), Value::Array(clips));
                None
            }
            Err(error) => Some(error),
        }
    };
    if let Some(reason) = block {
        store::object(&mut agreed).insert("outOfStep".into(), json!(reason));
    } else {
        let mut current = live.project.clone();
        let mut probe = (*current).clone();
        if edited || comments(&mut probe, &next) {
            app.script
                .locks
                .may_write(id, &app.script.timing())
                .map_err(|e| e.message)?;
            let saved = app
                .store
                .update(project, "script", |p| {
                    if p.script != live.project.script || p.clips != live.project.clips {
                        return Err("The project changed during script sync.".into());
                    }
                    if edited {
                        speech = from_script(p, &script, link)?;
                    }
                    comments(p, &next);
                    Ok(())
                })?
                .0;
            current = saved.project;
            project_rev = saved.rev;
        }
        agreed = baseline(project, &next, Some(&current));
    }
    let moved = store::clips(&script) != store::clips(&next);
    if moved || &agreed != link {
        if app
            .store
            .get(project)
            .is_none_or(|now| now.rev != project_rev)
        {
            return Ok(None);
        }
        let saved = app
            .script
            .update(
                &dir,
                |s| {
                    let fields = store::object(s);
                    fields.insert("edit".into(), agreed);
                    if moved {
                        fields.insert("clips".into(), json!(store::clips(&next)));
                    }
                },
                !moved,
            )
            .map_err(|e| e.message)?;
        if moved {
            versions::keep(&dir, versions::Author::Edit, &script, &saved);
        }
    }
    Ok(Some(speech))
}

// Older projects had no origin ids, and early native builds saved the
// origins but no comparison point. Adopt only an unchanged, one-to-one cut.
fn same_blocks(before: &[ScriptBlock], now: &[ScriptBlock]) -> bool {
    !before.is_empty()
        && before.len() == now.len()
        && before.iter().zip(now).all(|(a, b)| {
            if origin(a).is_some() && origin(a) != origin(b) {
                return false;
            }
            match (a, b) {
                (
                    ScriptBlock::Narration { text: a, .. },
                    ScriptBlock::Narration { text: b, .. },
                ) => a.trim() == b.trim(),
                (
                    ScriptBlock::Footage {
                        file: a,
                        start: s1,
                        end: e1,
                        ..
                    },
                    ScriptBlock::Footage {
                        file: b,
                        start: s2,
                        end: e2,
                        ..
                    },
                ) => a == b && (s1 - s2).abs() < 1. && (e1 - e2).abs() < 1.,
                _ => false,
            }
        })
}
fn adopt(app: &App, project: &str, id: &str) -> Result<(), String> {
    if app.store.unavailable(project).is_some()
        || app.project_scripts.working(project)
        || app.script.working(id)
    {
        return Ok(());
    }
    let data = super::data_of(app);
    let dir = store::script_dir(&data, id).map_err(|e| e.message)?;
    let gate = app.script.save_lock(&dir);
    let _held = gate.lock();
    let Ok(script) = app.script.read_for(app, &data, id) else {
        return Ok(());
    };
    if script.get("edit").is_some_and(|v| !v.is_null()) || store::text(&script, "status") != "ready"
    {
        return Ok(());
    }
    let Some(live) = app.store.get(project) else {
        return Ok(());
    };
    if script_id(&live.project) != Some(id) {
        return Ok(());
    }
    let Ok(parsed) = script_handoff::to_parsed(&script, &HashMap::new()) else {
        return Ok(());
    };
    if !same_blocks(blocks(&live.project), &parsed.blocks) {
        return Ok(());
    }
    app.script
        .locks
        .may_write(id, &app.script.timing())
        .map_err(|e| e.message)?;
    let mut current = live.project;
    if blocks(&current).iter().all(|b| origin(b).is_none()) {
        current = app
            .store
            .update(project, "script", |p| {
                if p.script != current.script {
                    return Err("The project changed while linking its script.".into());
                }
                for (b, from) in p
                    .script
                    .iter_mut()
                    .flat_map(|s| &mut s.blocks)
                    .zip(parsed.blocks)
                {
                    match b {
                        ScriptBlock::Footage { origin: slot, .. }
                        | ScriptBlock::Narration { origin: slot, .. } => {
                            *slot = origin(&from).map(str::to_owned)
                        }
                    }
                }
                Ok(())
            })?
            .0
            .project;
    } else if !blocks(&current)
        .iter()
        .zip(&parsed.blocks)
        .all(|(a, b)| origin(a) == origin(b))
    {
        return Ok(());
    }
    let agreed = baseline(project, &script, Some(&current));
    app.script
        .update(
            &dir,
            |s| {
                store::object(s).insert("edit".into(), agreed);
            },
            true,
        )
        .map_err(|e| e.message)?;
    Ok(())
}

#[derive(Default, Debug)]
struct Narration {
    project: String,
    revision: Option<Value>,
    added: HashSet<String>,
    retakes: Vec<(String, String)>,
}

impl Narration {
    // Only an explicit channel voice on a locally changed script. Neither
    // replaying project events nor adopting old projects should spend credit.
    fn approved(&self, app: &App, id: &str) -> Option<Arc<Project>> {
        if app.store.unavailable(&self.project).is_some() {
            return None;
        }
        let p = app.store.get(&self.project)?.project;
        if script_id(&p) != Some(id) || app.project_scripts.working(&p.id) || app.script.working(id)
        {
            return None;
        }
        let channel = app.channels.channel_of(p.channel.as_deref())?;
        if channel.pointer("/narration/kind")?.as_str()? != "voice"
            || crate::script_import::narration_of(app, &p) != "house"
            || crate::project_script::held_for(app.store.home(), &p).is_some()
        {
            return None;
        }
        let script = app.script.read_for(app, &super::data_of(app), id).ok()?;
        let link = script.get("edit")?;
        if script.get("revision") != self.revision.as_ref()
            || store::text(link, "project") != self.project
            || link.get("outOfStep").is_some()
            || changed(&script, link)
        {
            return None;
        }
        Some(p)
    }

    async fn speak(&self, app: &Arc<App>, id: &str) {
        for (origin_id, text) in &self.retakes {
            let Some(p) = self.approved(app, id) else {
                return;
            };
            let Some(at) = blocks(&p)
                .iter()
                .filter(|b| matches!(b,ScriptBlock::Narration{text,..} if !text.trim().is_empty()))
                .position(|b| {
                    origin(b) == Some(origin_id)
                        && matches!(b,ScriptBlock::Narration{text:now,..} if now==text)
                })
            else {
                continue;
            };
            if let Err(error) =
                crate::voiceover::revoice_for(app, &p.id, at + 1, Some(text), true, Some(&p)).await
            {
                crate::diag::warn(
                    "script",
                    &format!("{}: updating cut-in {}: {error}", p.id, at + 1),
                );
            }
        }
        if !self.added.is_empty() {
            let Some(p) = self.approved(app, id) else {
                return;
            };
            if let Err(error) =
                crate::voiceover::generate_for(app, &self.project, true, Some((&p, &self.added)))
                    .await
            {
                crate::diag::warn(
                    "script",
                    &format!("{}: voicing added cut-ins: {error}", self.project),
                );
            }
        }
    }
}

pub(super) fn start(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let Some(app) = weak.upgrade() else { return };
        let _ = tokio::task::spawn_blocking(move || {
            for project in app.store.visible() {
                if let Some(id) = project
                    .script_source
                    .as_deref()
                    .and_then(crate::project_script::script_of_source)
                {
                    if let Err(error) = adopt(&app, &project.id, id) {
                        crate::diag::warn("script", &error);
                    }
                }
            }
        })
        .await;
    });
    let mut events = app.store.events.subscribe();
    let (send, mut saves) = tokio::sync::mpsc::unbounded_channel();
    app.script.on_saved(move |id, body| {
        if let Some(link) = body
            .get("edit")
            .filter(|link| link.is_object() && link.get("outOfStep").is_none())
        {
            let request = body
                .get("revision")
                .filter(|_| changed(body, link))
                .cloned();
            let _ = send.send((id.to_owned(), request));
        }
    });
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut queue = HashMap::<String, (Instant, Option<Value>)>::new();
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        let delay = Duration::from_millis(1500);
        loop {
            tokio::select! {
                event=events.recv()=>match event{
                    Ok(event)=>{
                        if let Some(change)=event.change.as_ref().filter(|c| !matches!(c.origin.as_str(),"script"|"cloud"|"ui-home")){
                            if let Some(id)=script_id(&change.after.project){
                                queue.entry(id.to_owned()).or_insert((Instant::now(),None)).0=Instant::now()+delay;
                            }
                        }
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Closed)=>break,
                    Err(_)=>{},
                },
                save=saves.recv()=>if let Some((id,revision))=save{queue.insert(id,(Instant::now()+delay,revision));}else{break},
                _=tick.tick()=>{
                    let Some(app)=weak.upgrade() else{break};
                    let Some(id)=queue.iter().find(|(_, (due,_))| *due<=Instant::now()).map(|(id,_)|id.clone()) else{continue};
                    let Some((_,revision))=queue.remove(&id) else{continue};
                    let key=id.clone();
                    let shared=app.clone();
                    match tokio::task::spawn_blocking(move||reconcile(&shared,&key)).await{
                        Ok(Ok(None))=>{queue.insert(id,(Instant::now()+Duration::from_secs(10),revision));},
                        Ok(Ok(Some(todo))) if revision.is_some()&&todo.revision==revision && (!todo.added.is_empty()||!todo.retakes.is_empty())=>{
                            tokio::spawn(async move{todo.speak(&app,&id).await;});
                        }
                        Ok(Err(error))=>crate::diag::warn("script",&format!("{id}: {error}")),
                        Err(error)=>crate::diag::warn("script",&error.to_string()),
                        _=>{},
                    }
                },
            }
        }
    });
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    fn fixture() -> (Project, Value, Value) {
        let script = json!({
            "id":"5c41","status":"ready","revision":1,"title":"Case","sourceUrl":"https://youtu.be/dQw4w9WgXcQ","durationMs":60000,
            "clips":[
                {"id":"a","startMs":0,"endMs":10000},
                {"id":"n","kind":"cut-in","startMs":0,"endMs":3000,"narration":"Then the call came in, from a home."},
                {"id":"b","startMs":20000,"endMs":30000}
            ]
        });
        let mut p = Project::new(
            "p1".into(),
            "Case".into(),
            serde_json::from_value(json!({"width":1920,"height":1080,"fps":30,"ntsc":false}))
                .unwrap(),
        );
        p.media.push(serde_json::from_value(json!({"id":"m1","name":"Bodycam.mp4","path":"/tmp/b.mp4","kind":"video","duration":60.0,"width":1440,"height":1080,"fps":30,"has_audio":true})).unwrap());
        let mut parsed = script_handoff::to_parsed(&script, &HashMap::new()).unwrap();
        for b in &mut parsed.blocks {
            if let ScriptBlock::Footage { media, .. } = b {
                *media = Some("m1".into());
            }
        }
        p.script = Some(edit_core::Script {
            source: Some("writer:5c41".into()),
            blocks: parsed.blocks,
        });
        script_layout::lay_out(&mut p);
        let link = baseline(&p.id, &script, Some(&p));
        (p, script, link)
    }

    #[test]
    fn two_clocks_follow_outer_edges_only() {
        let (mut p, script, link) = fixture();
        assert_eq!(script_id(&p), Some("5c41"));
        assert!(!changed(&script, &link));
        assert_eq!(
            from_edit(&p, &script, &link).unwrap(),
            store::clips(&script)
        );
        edit_core::remove_time(&mut p, 90, 120);
        assert_eq!(
            from_edit(&p, &script, &link).unwrap(),
            store::clips(&script)
        );
        edit_core::remove_time(&mut p, 0, 30);
        let moved = from_edit(&p, &script, &link).unwrap();
        assert_eq!(moved[0]["startMs"], 1000);
        assert_eq!(moved[0]["endMs"], 10000);
        assert_eq!(moved[2]["startMs"], 20000);
    }

    #[test]
    fn script_trims_ripple_linked_sound_and_edits_the_card() {
        let (mut p, mut script, link) = fixture();
        script["clips"][0]["startMs"] = json!(2000);
        script["clips"][0]["endMs"] = json!(8000);
        script["clips"][1]["narration"] = json!("Changed.");
        from_script(&mut p, &script, &link).unwrap();
        assert_eq!(span(&p, "a"), Some((0, 180)));
        assert_eq!(span(&p, "n"), Some((180, 270)));
        assert_eq!(span(&p, "b"), Some((270, 570)));
        assert_eq!(
            p.clips
                .iter()
                .filter(|c| c.start == 0 && c.duration == 180)
                .count(),
            2
        );
        assert_eq!(side(&p, "n").unwrap()["text"], "Changed.");
        assert!(p
            .clips
            .iter()
            .any(|c| matches!(&c.content,ClipContent::Text{text,..} if text=="Changed.")));
        p.validate().unwrap();
        let link = baseline(&p.id, &script, Some(&p));
        script["clips"][0]["startMs"] = json!(0);
        script["clips"][0]["endMs"] = json!(10000);
        from_script(&mut p, &script, &link).unwrap();
        assert_eq!(span(&p, "a"), Some((0, 300)));
        assert_eq!(span(&p, "n"), Some((300, 390)));
        p.validate().unwrap();
    }

    #[test]
    fn added_ranges_and_cards_are_placed_in_order() {
        let (mut p, mut script, link) = fixture();
        let clips = script["clips"].as_array_mut().unwrap();
        clips.remove(1);
        clips.insert(1, json!({"id":"x","startMs":31000,"endMs":32000}));
        clips.insert(
            2,
            json!({"id":"y","kind":"cut-in","narration":"Added.","startMs":0,"endMs":3000}),
        );
        from_script(&mut p, &script, &link).unwrap();
        assert_eq!(span(&p, "x"), Some((300, 330)));
        assert_eq!(span(&p, "y"), Some((330, 420)));
        assert_eq!(span(&p, "b"), Some((420, 720)));
        assert_eq!(span(&p, "n"), None);
        p.validate().unwrap();
    }

    #[test]
    fn a_trim_never_applies_twice_when_the_script_save_was_interrupted() {
        let (mut p, mut script, link) = fixture();
        script["clips"][0]["startMs"] = json!(2000);
        from_script(&mut p, &script, &link).unwrap();
        assert!(from_edit(&p, &script, &link).is_err());
        assert_eq!(span(&p, "a"), Some((0, 240)));
    }

    #[test]
    fn a_conflicting_deletion_reorder_or_unavailable_extension_cannot_destroy_the_edit() {
        let (mut p, mut script, link) = fixture();
        assert!(trim(&mut p, "a", true, -1.).is_err());
        let clips = script["clips"].as_array_mut().unwrap();
        clips.swap(0, 2);
        assert!(from_edit(&p, &script, &link).is_err());
        let clips = script["clips"].as_array_mut().unwrap();
        clips.swap(0, 2);
        clips.remove(0);
        edit_core::remove_time(&mut p, 0, 30);
        assert!(from_edit(&p, &script, &link).is_err());
    }

    #[tokio::test]
    async fn edits_and_pulled_comments_survive_round_trip_without_extra_revisions() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let (p, script, _) = fixture();
        app.store.put(p, "test").unwrap();
        let dir = store::script_dir(&super::super::data_of(&app), "5c41").unwrap();
        app.script.write(&dir, &script).unwrap();
        link(&app, "5c41", "p1", &script);
        reconcile(&app, "5c41").unwrap();
        app.store
            .update("p1", "test", |p| {
                edit_core::remove_time(p, 0, 30);
                Ok(())
            })
            .unwrap();
        reconcile(&app, "5c41").unwrap();
        let mut pulled = store::read(&dir).unwrap();
        assert_eq!(pulled["clips"][0]["startMs"], 1000);
        assert_eq!(pulled["revision"], 2);
        assert!(!versions::list(&dir).is_empty());
        pulled["clips"][1]["notes"] = json!([{"id":"n1","text":"edit: porch","anchor":{"start":23,"end":34,"quote":"from a home"}}]);
        std::fs::write(dir.join("script.json"), pulled.to_string()).unwrap();
        catch_up_comments(&app, "p1");
        let live = app.store.get("p1").unwrap();
        assert!(
            matches!(&blocks(&live.project)[1],ScriptBlock::Narration{comments,..} if comments.len()==1)
        );
        reconcile(&app, "5c41").unwrap();
        assert_eq!(app.store.get("p1").unwrap().rev, live.rev);
        assert_eq!(store::read(&dir).unwrap()["revision"], 2);
    }

    #[test]
    fn legacy_edits_link_only_while_the_words_and_recordings_still_match() {
        let (p, script, _) = fixture();
        let mut parsed = script_handoff::to_parsed(&script, &HashMap::new()).unwrap();
        assert!(same_blocks(blocks(&p), &parsed.blocks));
        if let Some(ScriptBlock::Narration { text, .. }) = parsed.blocks.get_mut(1) {
            text.push_str(" New.")
        };
        assert!(!same_blocks(blocks(&p), &parsed.blocks));
    }

    #[test]
    fn never_erase_a_script_when_its_edit_was_rebuilt() {
        let (mut p, mut script, link) = fixture();
        let mut kept = link;
        script["clips"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"old","startMs":40000,"endMs":41000}));
        kept["clips"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"old","edit":{}}));
        p.script.as_mut().unwrap().blocks.clear();
        assert!(from_edit(&p, &script, &kept).is_err());
        assert_eq!(store::clips(&script).len(), 4);
    }

    #[test]
    fn comments_are_idempotent_and_anchors_reach_the_agent() {
        let (mut p, mut script, _) = fixture();
        let before = p.clips.clone();
        script["clips"][1]["notes"] = json!([{"id":"n1","text":"edit: porch","anchor":{"start":23,"end":34,"quote":"from a home"}}]);
        assert!(comments(&mut p, &script));
        assert!(!comments(&mut p, &script));
        assert_eq!(p.clips, before);
        let found = crate::store::Live {
            rev: 1,
            project: Arc::new(p.clone()),
            json: "".into(),
        };
        let context = crate::mcp::tools::review::edit_context(&found, &json!({}), json!({}));
        assert_eq!(
            context["script_comments"],
            json!([{"at":359,"cut_in":1,"on":"from a home","text":"edit: porch"}])
        );
        script["clips"][1]["notes"] = json!([]);
        assert!(comments(&mut p, &script));
        assert!(!comments(&mut p, &script));
    }
}
