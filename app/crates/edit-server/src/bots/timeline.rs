//! What a bot reviews an edit by: its timeline as rows, and the looks and listens its own agent has.
//!
//!   GET  /api/bots/projects/{id}/timeline    ?start=&end=&only=music,graphic: `{rows, problems, …}` in timeline order,
//!                                            `ROWS` at a time (`next`: where to carry on)
//!   POST /api/bots/projects/{id}/look        {kind, start, end} → {text, pictures}: `LOOKS`
//!
//! Every time is in seconds of the edit. A row says what its clip is to somebody watching (`kind_of`), not which kind of
//! clip Edit lays it as. What has to line up is said, so nobody works it out from two lists: a sound or music by the
//! picture change it's nearest (`lands_on`: how far off it starts, and how far off its loudest hit or a riser's end is,
//! negative before it), and a graphic whose lines type on by when each does (`types`), which its typing sounds go by.
//!
//! `problems` is what Edit's checks say of that stretch, as `review_edit` gives its agent. They're advice: a person may
//! have asked for what they flag.
//!
//! The looks are the agent's tools, run as they are for it. None changes the edit.

use std::collections::HashMap;

use edit_core::{Clip, ClipContent, MediaKind, ScriptBlock};

use super::*;
use crate::checks::sounds;
use crate::checks::view::{is_narration, is_subtitle, text_of, two, View};

/// About 12,000 tokens: what a bot reads in one go.
const ROWS: usize = 150;
const PROBLEMS: usize = 60;
/// How far from a picture change a sound is still taken to be for it, in seconds.
const NEAR: f64 = 1.5;

/// What can be looked at or listened to: the bot's word for it, the agent's tool, and the longest stretch in seconds.
const LOOKS: [(&str, &str, f64); 4] = [
    ("shots", "check_shots", 120.0),
    ("frames", "contact_sheet", 600.0),
    ("sound", "check_sound", 120.0),
    ("shared_sound", "check_sound", 120.0),
];

const KINDS: [&str; 12] = [
    "footage",
    "b_roll",
    "picture",
    "graphic",
    "title",
    "subtitle",
    "look",
    "background",
    "footage_sound",
    "voice_over",
    "music",
    "sound_effect",
];

fn kind_of(view: &View, clip: &Clip) -> &'static str {
    match &clip.content {
        ClipContent::Video { .. } => match view.media(clip) {
            Some(media) if media.effect.is_some() => "graphic",
            Some(media) if media.kind == MediaKind::Image => "picture",
            _ if view.on_base(clip) => "footage",
            _ => "b_roll",
        },
        ClipContent::Text { .. } if is_subtitle(clip) => "subtitle",
        ClipContent::Text { .. } => "title",
        ClipContent::Adjustment { .. } => "look",
        ClipContent::Solid { .. } | ClipContent::Waveform { .. } => "background",
        ClipContent::Audio { .. } if is_narration(clip) || view.is_voiceover(clip) => "voice_over",
        ClipContent::Audio { .. } if view.is_music(clip) => "music",
        ClipContent::Audio { .. } => match view.source(clip) {
            Some(media) if media.kind == MediaKind::Audio => "sound_effect",
            _ => "footage_sound",
        },
    }
}

/// Something on screen a sound can be for: when, what, and the clip it's in.
struct Change<'a> {
    at: f64,
    what: &'static str,
    clip: &'a Clip,
}

/// Where the picture changes: each shot, picture, graphic and title as it comes up, and each line as it types on.
fn changes<'a>(view: &View<'a>) -> Vec<Change<'a>> {
    let mut found = Vec::new();
    for clip in view.shown() {
        let what = kind_of(view, clip);
        if !matches!(what, "footage" | "b_roll" | "picture" | "graphic" | "title") {
            continue;
        }
        let at = view.seconds(clip.start);
        found.push(Change { at, what, clip });
        let typed = typed(view, clip).into_iter();
        found.extend(typed.map(|[at, _]| Change {
            at,
            what: "typing",
            clip,
        }));
    }
    found.sort_by(|a, b| a.at.total_cmp(&b.at));
    found
}

/// When each line of a graphic types on, from its first letter to its last.
fn typed(view: &View, clip: &Clip) -> Vec<[f64; 2]> {
    let lines = view.media(clip).map_or(&[][..], |media| &media.typing);
    let times = lines.iter().filter_map(|[from, to]| {
        let end = plays_at(view, clip, *to).unwrap_or(view.seconds(clip.end()));
        Some([plays_at(view, clip, *from)?, end])
    });
    times.collect()
}

/// Where second `at` of the clip's file plays on the timeline, when the clip plays it.
fn plays_at(view: &View, clip: &Clip, at: f64) -> Option<f64> {
    let (from, to, speed) = view.played(clip);
    (at >= from && at < to && speed > 0.0).then(|| view.seconds(clip.start) + (at - from) / speed)
}

/// The change a sound is nearest: by its loudest hit when its file has one, a riser by its end, others by their start.
fn lands_on(view: &View, changes: &[Change], clip: &Clip, hit: Option<f64>) -> Option<Value> {
    let (start, end) = (view.seconds(clip.start), view.seconds(clip.end()));
    let riser = hit.is_none() && sounds::is_riser(&sounds::named(view, clip));
    let sounds = hit.unwrap_or(if riser { end } else { start });
    let after = changes.partition_point(|change| change.at < sounds);
    let beside = [after.checked_sub(1), Some(after)];
    let off = |change: &Change| (change.at - sounds).abs();
    let on = beside
        .into_iter()
        .flatten()
        .filter_map(|index| changes.get(index))
        .min_by(|a, b| off(a).total_cmp(&off(b)))
        .filter(|change| off(change) <= NEAR)?;
    let mut row = Map::new();
    row.put("at", json!(two(on.at)));
    row.put("what", json!(on.what));
    row.put("id", json!(on.clip.id));
    row.put("starts_off", json!(two(start - on.at)));
    row.put_some("hits_off", hit.map(|hit| two(hit - on.at)));
    row.put_some("ends_off", riser.then(|| two(end - on.at)));
    Some(Value::Object(row))
}

fn row(
    view: &View,
    changes: &[Change],
    said: &HashMap<&str, &str>,
    clip: &Clip,
    kind: &'static str,
) -> Value {
    let media = view.media(clip);
    let mut row = Map::new();
    row.put("id", json!(clip.id));
    row.put("kind", json!(kind));
    row.put("at", json!(two(view.seconds(clip.start))));
    row.put("until", json!(two(view.seconds(clip.end()))));
    row.put("track", json!(view.project.track_label(&clip.track)));
    let named = clip.name.as_deref().filter(|name| !name.is_empty());
    let file = media.map(|media| media.name.as_str());
    let name = named.or(file).filter(|_| !clip.is_text());
    row.put_some("name", name);
    row.put_some("file", file.filter(|file| Some(*file) != name));
    row.put_some("text", Some(text_of(clip)).filter(|text| !text.is_empty()));
    row.put_some("says", said.get(clip.id.as_str()));
    if clip.is_audio() {
        row.put("volume_db", json!(two(f64::from(clip.volume_db()))));
        if !view.heard(clip) {
            row.put("muted", json!(true));
        }
    } else if !view.visible(clip) {
        row.put("hidden", json!(true));
    }
    if matches!(kind, "footage" | "b_roll" | "footage_sound") {
        let (from, _, speed) = view.played(clip);
        row.put("from", json!(two(from)));
        row.put_some("speed", Some(two(speed)).filter(|speed| *speed != 1.0));
    }
    if let Some(media) = media {
        let typed = typed(view, clip);
        let types = typed.iter().map(|line| line.map(two)).collect::<Vec<_>>();
        row.put_some("types", Some(types).filter(|types| !types.is_empty()));
        if matches!(kind, "sound_effect" | "music") {
            let hit = media
                .markers
                .iter()
                .find(|marker| marker.name == crate::library::HIT)
                .and_then(|marker| plays_at(view, clip, marker.time));
            row.put_some("lands_on", lands_on(view, changes, clip, hit));
        }
    }
    Value::Object(row)
}

/// A check's finding with its places in seconds.
fn problem(view: &View, issue: &Value) -> Value {
    let mut row = issue.as_object().cloned().unwrap_or_default();
    let seconds = |frame: i64| json!(two(view.seconds(frame)));
    let at = crate::checks::place_of(issue);
    for place in ["at", "start", "frame"] {
        row.remove(place);
    }
    row.put_some("at", at.map(seconds));
    if let Some(end) = row.remove("end").and_then(|end| end.as_i64()) {
        row.put("until", seconds(end));
    }
    for (from, to) in [("line", "belongs"), ("starts", "also_at")] {
        if let Some(Value::Array(frames)) = row.remove(from) {
            let places: Vec<_> = frames
                .iter()
                .filter_map(Value::as_i64)
                .map(seconds)
                .collect();
            row.put(to, json!(places));
        }
    }
    Value::Object(row)
}

/// The rows of `[from, to)` seconds, and where to carry on when they don't all fit.
fn rows(view: &View, from: f64, to: f64, only: &[&str]) -> (Vec<Value>, Option<f64>) {
    let blocks = view.project.script_blocks().iter();
    let said: HashMap<&str, &str> = blocks
        .filter_map(|block| match block {
            ScriptBlock::Narration {
                text, voiceover, ..
            } => Some((voiceover.as_deref()?, text.as_str())),
            ScriptBlock::Footage { .. } => None,
        })
        .collect();
    let mut found: Vec<(&Clip, &'static str)> = view
        .clips()
        .filter(|clip| view.seconds(clip.end()) > from && view.seconds(clip.start) < to)
        .map(|clip| (clip, kind_of(view, clip)))
        .filter(|(_, kind)| only.is_empty() || only.contains(kind))
        .collect();
    found.sort_by_key(|(clip, _)| (clip.start, clip.is_audio(), view.level(clip)));
    // Those already playing at the start come with every page and don't count, so each page gets further.
    let playing = found.partition_point(|(clip, _)| view.seconds(clip.start) < from);
    let next = found
        .get(playing + ROWS)
        .map(|(clip, _)| clip.start)
        .filter(|start| view.seconds(*start) > from);
    if let Some(next) = next {
        found.retain(|(clip, _)| clip.start < next);
    }
    let changes = changes(view);
    let rows = found.iter();
    (
        rows.map(|(clip, kind)| row(view, &changes, &said, clip, kind))
            .collect(),
        next.map(|next| view.seconds(next)),
    )
}

pub(super) async fn timeline(Target(app, id): Target, uri: Uri) -> Reply {
    let live = load_or_404(&app, &id).await?;
    let audit = crate::checks::audited(&app, &live).await.map_err(failed)?;
    let answer = blocking(move || -> ApiResult<Value> {
        let view = View::new(&live.project);
        let length = view.seconds(view.total);
        let time = |name| uri.finite_param(name).filter(|&value| value >= 0.0);
        let from = time("start").unwrap_or(0.0);
        let to = time("end").unwrap_or(length).min(length);
        if from >= length {
            return Err(too_late("edit", length));
        }
        bad_if(to <= from, "end comes after start")?;
        let only = uri.param("only").unwrap_or_default();
        let only: Vec<&str> = only.split(',').filter(|one| !one.is_empty()).collect();
        if only.iter().any(|one| !KINDS.contains(one)) {
            return Err(bad(format!("only is some of: {}", KINDS.join(", "))));
        }
        let (rows, next) = rows(&view, from, to, &only);
        let shown = next.unwrap_or(to);
        let found: Vec<Value> = audit
            .items("issues")
            .iter()
            .filter(|issue| {
                let at = crate::checks::place_of(issue).map(|frame| view.seconds(frame));
                at.map_or(from == 0.0, |at| at >= from && at < shown)
            })
            .map(|issue| problem(&view, issue))
            .collect();
        let mut answer = Map::new();
        answer.put("length", json!(two(length)));
        answer.put("start", json!(two(from)));
        answer.put("end", json!(two(shown)));
        answer.put_some("next", next.map(two));
        answer.put("rev", json!(live.rev));
        answer.put("rows", json!(rows));
        let more = found.len().saturating_sub(PROBLEMS);
        answer.put("problems", json!(found.get(..PROBLEMS).unwrap_or(&found)));
        answer.put_some("more_problems", Some(more).filter(|more| *more > 0));
        if crate::checks::is_pending(&audit) {
            answer.put("still_checking", json!(true));
        }
        Ok(Value::Object(answer))
    })
    .await??;
    Ok(Json(answer).into_response())
}

pub(super) async fn look(Target(app, id): Target, body: Body) -> Reply {
    let kind = body.string("kind")?.unwrap_or_default();
    let Some((_, tool, most)) = LOOKS.iter().find(|(name, _, _)| *name == kind) else {
        let names = LOOKS.map(|(name, _, _)| name).join(", ");
        return Err(bad(format!("kind is one of: {names}")));
    };
    let time = |name: &str| -> ApiResult<f64> {
        let value = body.value(name)?.and_then(|value| value.as_f64());
        value
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or_else(|| bad(format!("{name} is a time in seconds")))
    };
    let (start, end) = (time("start")?, time("end")?);
    bad_if(end <= start, "end comes after start")?;
    if end - start > *most {
        return Err(bad(format!(
            "{kind} take up to {most:.0} seconds at a time"
        )));
    }
    let live = load_or_404(&app, &id).await?;
    let length = live.project.duration() as f64 / live.project.fps();
    if start >= length {
        return Err(too_late("edit", length));
    }
    let mut asked = json!({ "start": start, "end": end.min(length) });
    if kind == "shared_sound" {
        asked.put_if_object("of", json!("review"));
    }
    let caller = crate::mcp::Caller::outside("bot");
    let content = tokio::time::timeout(
        CLIP_WAIT,
        crate::mcp::call(&app, tool, asked, Some(id), caller),
    )
    .await
    .map_err(|_| failed("that took too long: ask for a shorter stretch"))?
    .map_err(|why| bad(diag::for_team(&why.message())))?;
    let (mut said, mut pictures) = (Vec::new(), Vec::new());
    for one in &content {
        match one {
            crate::mcp::Content::Text(text) => {
                // Where the picture is kept here is for the agent alone.
                let lines = text.lines().filter(|line| !line.starts_with("(file: "));
                said.extend(lines.map(diag::for_team));
            }
            crate::mcp::Content::Image { data, mime } => pictures.push(json!({
                "data": base64::engine::general_purpose::STANDARD.encode(data),
                "mime": mime,
            })),
        }
    }
    Ok(Json(json!({ "text": said.join("\n"), "pictures": pictures })).into_response())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Two shots, a graphic whose line types, and the sounds put to them.
    pub(in crate::bots) fn project() -> edit_core::Project {
        let mut project = edit_core::Project::new("p1".into(), "Case".into(), Default::default());
        let fps = project.fps();
        let tracks = json!([
            {"id": "v1", "kind": "video"}, {"id": "v2", "kind": "video"},
            {"id": "a1", "kind": "audio"}, {"id": "a2", "kind": "audio", "muted": true},
            {"id": "a3", "kind": "audio"}, {"id": "a4", "kind": "audio"}
        ]);
        let media = json!([
            {"id": "cam", "name": "cam.mp4", "path": "/cam.mp4", "kind": "video", "duration": 100.0, "width": 1920, "height": 1080, "fps": 30.0, "has_audio": true},
            {"id": "key", "name": "key-line", "path": "/k.mp4", "kind": "video", "duration": 10.0, "width": 1920, "height": 1080, "fps": 30.0, "has_audio": false, "effect": "key-line", "typing": [[1.0, 2.0], [30.0, 31.0]]},
            {"id": "hit", "name": "Boom.wav", "path": "/b.wav", "kind": "audio", "duration": 2.0, "width": 0, "height": 0, "fps": 0.0, "has_audio": true, "markers": [{"time": 0.5, "name": "hit"}]},
            {"id": "rise", "name": "Riser.wav", "path": "/r.wav", "kind": "audio", "duration": 2.0, "width": 0, "height": 0, "fps": 0.0, "has_audio": true},
            {"id": "keys", "name": "Typing.wav", "path": "/t.wav", "kind": "audio", "duration": 2.0, "width": 0, "height": 0, "fps": 0.0, "has_audio": true},
            {"id": "song", "name": "Song.mp3", "path": "/s.mp3", "kind": "audio", "duration": 180.0, "width": 0, "height": 0, "fps": 0.0, "has_audio": true}
        ]);
        let clip = |id: &str, track: &str, media: &str, at: f64, long: f64| {
            json!({"id": id, "track": track, "media": media, "type": if track.starts_with('v') { "video" } else { "audio" },
                "start": (at * fps).round() as i64, "duration": (long * fps).round() as i64, "source_in": 0.0})
        };
        let clips = json!([
            clip("shot", "v1", "cam", 0.0, 10.0),
            clip("own", "a3", "cam", 0.0, 10.0),
            clip("next", "v1", "cam", 10.0, 10.0),
            clip("line", "v2", "key", 14.0, 5.0),
            clip("boom", "a1", "hit", 9.6, 2.0),
            clip("riser", "a4", "rise", 8.0, 2.0),
            clip("typing", "a1", "keys", 15.1, 1.0),
            clip("bed", "a2", "song", 5.0, 15.0),
        ]);
        project.tracks = serde_json::from_value(tracks).unwrap();
        project.media = serde_json::from_value(media).unwrap();
        project.clips = serde_json::from_value(clips).unwrap();
        project
    }

    fn shown(from: f64, to: f64, only: &[&str]) -> HashMap<String, Value> {
        let project = project();
        let (rows, next) = rows(&View::new(&project), from, to, only);
        assert!(next.is_none());
        let named = |row: Value| (row.text("id").to_owned(), row);
        rows.into_iter().map(named).collect()
    }

    #[test]
    fn each_row_says_what_it_is_and_what_a_sound_lands_on() {
        let all = shown(0.0, 20.0, &[]);
        let kinds = [
            ("shot", "footage"),
            ("own", "footage_sound"),
            ("line", "graphic"),
            ("boom", "sound_effect"),
            ("bed", "music"),
        ];
        for (id, kind) in kinds {
            assert_eq!(all[id]["kind"], kind, "{id}");
        }
        // Its hit is half a second in: 0.1 s after the cut, though it starts 0.4 s before.
        assert_eq!(
            all["boom"]["lands_on"],
            json!({"at": 10.0, "what": "footage", "id": "next", "starts_off": -0.4, "hits_off": 0.1})
        );
        assert_eq!(all["riser"]["lands_on"]["ends_off"], 0.0);
        assert_eq!(all["riser"]["lands_on"]["id"], "next");
        // A line typed past where the clip ends is never seen.
        assert_eq!(all["line"]["types"], json!([[15.0, 16.0]]));
        assert_eq!(all["typing"]["lands_on"]["what"], "typing");
        assert_eq!(all["typing"]["lands_on"]["starts_off"], 0.1);
        assert!(
            all["bed"].get("lands_on").is_none(),
            "nothing changes near it"
        );
        assert_eq!(all["bed"]["muted"], true);
    }

    #[test]
    fn a_stretch_has_what_plays_in_it_and_only_the_kinds_asked_for() {
        let mut ids: Vec<String> = shown(14.5, 16.0, &[]).into_keys().collect();
        ids.sort();
        assert_eq!(ids, ["bed", "line", "next", "typing"]);
        let sounds = shown(0.0, 20.0, &["sound_effect"]);
        assert_eq!(sounds.len(), 3);
        // The change a sound lands on counts, asked for or not.
        assert_eq!(sounds["boom"]["lands_on"]["id"], "next");
    }

    #[test]
    fn a_long_edit_comes_a_page_at_a_time_and_each_gets_further() {
        let mut project = project();
        let bed = project
            .clips
            .iter()
            .find(|clip| clip.id == "bed")
            .cloned()
            .unwrap();
        for index in 0..400 {
            let mut clip = bed.clone();
            clip.id = format!("n{index}");
            clip.start = index * 3;
            project.clips.push(clip);
        }
        let view = View::new(&project);
        let (mut from, mut seen, mut pages) = (0.0, HashSet::new(), 0);
        loop {
            let (rows, next) = rows(&view, from, f64::MAX, &[]);
            seen.extend(rows.iter().map(|row| row.text("id").to_owned()));
            pages += 1;
            let Some(next) = next.map(two) else { break };
            assert!(next > from);
            from = next;
        }
        assert_eq!(seen.len(), project.clips.len());
        assert_eq!(pages, 3);
    }

    #[test]
    fn a_finding_is_placed_in_seconds() {
        let project = project();
        let found = json!({"kind": "typing_sound_off", "clip": "typing", "start": 453, "line": [450, 480], "fix": "start 450"});
        let fps = project.fps();
        let seconds = |frame: f64| two(frame / fps);
        assert_eq!(
            problem(&View::new(&project), &found),
            json!({"kind": "typing_sound_off", "clip": "typing", "at": seconds(453.0), "belongs": [seconds(450.0), seconds(480.0)], "fix": "start 450"})
        );
    }
}
