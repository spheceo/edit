//! The timeline a shared version carries, for the review page to draw under its player: what the edit's own timeline
//! shows (the web's `timelineRows.ts`, kind for kind), so a reviewer can point at the graphic or the sound they mean.
//!
//! `{ rows: [{ kind, blocks: [[startMs, endMs, name, level?]] }], covers?: [[startMs, endMs, name]] }`, at
//! `<export>/timeline.json` and named in the version's meta as `timelineKey`. A picture's `level` is its track's place
//! in the edit, the highest on top, so the page draws what covers something else above it. Only what the video itself
//! has: nothing on a hidden or a muted track, and names only, never a clip's id or a file's path. Left out because the
//! page has them already: the subtitles (the transcript's words, in the language watched) and the blurs and mutes
//! (`marks`).

use edit_core::{Clip, ClipContent, LibraryKind, Media, MediaKind, Project};
use serde_json::{json, Value};

use crate::mcp::tools::footage::is_voiceover;
use crate::team_docs::{matches, replaced};

/// Rows top to bottom, as Edit's timeline has them.
const ROWS: [&str; 9] = [
    "graphics",
    "captions",
    "cutins",
    "footage",
    "looks",
    "footsound",
    "voiceover",
    "music",
    "sfx",
];
/// The rows whose blocks cover one another: these say their track's level. Sounds only mix.
const PICTURES: [&str; 5] = ["graphics", "captions", "cutins", "footage", "looks"];
/// A name's most characters: the review page's own limit for a label.
const NAME_MOST: usize = 200;

/// The row a clip is in, "cover" for a cleaned strip over the footage, or `None` for what isn't sent.
fn kind_of(project: &Project, clip: &Clip) -> Option<&'static str> {
    let track = project.track(&clip.track);
    let sound = matches!(clip.content, ClipContent::Audio { .. });
    if track.is_some_and(|track| if sound { track.muted } else { track.hidden }) {
        return None;
    }
    match &clip.content {
        ClipContent::Text { .. } => {
            (!track.is_some_and(|track| track.subtitles)).then_some("captions")
        }
        ClipContent::Adjustment { blur, .. } => {
            let part = |size: f32, whole: u32| size > 0.0 && f64::from(size) < f64::from(whole);
            let boxed = part(blur.width, project.settings.width)
                || part(blur.height, project.settings.height);
            (!boxed).then_some("looks")
        }
        ClipContent::Audio { media, .. } => {
            let media = project.media(media);
            Some(if is_voiceover(project, clip) {
                "voiceover"
            } else if media.is_some_and(|media| media.kind == MediaKind::Video) {
                "footsound"
            } else if media.is_some_and(|media| media.library == Some(LibraryKind::Music)) {
                "music"
            } else {
                "sfx"
            })
        }
        ClipContent::Video { media, .. } => {
            let media = project.media(media);
            Some(if media.is_some_and(|media| media.cleans.is_some()) {
                "cover"
            } else if media.is_some_and(|media| media.effect.is_some()) {
                "graphics"
            } else if matches(
                crate::re!(r"^Cut-in \d+\b"),
                clip.name.as_deref().unwrap_or_default(),
            ) {
                "cutins"
            } else {
                "footage"
            })
        }
        // Solids and waveforms, and any picture Edit makes itself.
        _ => Some("graphics"),
    }
}

/// What a clip is called on screen: a caption by its words, any other by its own name or its media's, without the clip
/// id Edit names some by ("Text blur · c568").
fn name_of(project: &Project, clip: &Clip) -> String {
    let media = |id: &str| project.media(id).map(|media: &Media| media.name.as_str());
    let name = match &clip.content {
        ClipContent::Text { text, .. } => text.split_whitespace().collect::<Vec<_>>().join(" "),
        ClipContent::Video { media: id, .. } | ClipContent::Audio { media: id, .. } => {
            let name = clip.name.as_deref().or_else(|| media(id));
            shown(name.unwrap_or_default())
        }
        _ => shown(clip.name.as_deref().unwrap_or_default()),
    };
    name.chars().take(NAME_MOST).collect()
}

fn shown(name: &str) -> String {
    replaced(crate::re!(r"\s·\s(c\d+|extension of c\d+)$"), name, "")
        .trim()
        .to_owned()
}

/// The clip a block of the timeline is in the edit now: the one of its row and name running at `frame`, else the
/// nearest of them. `None` once it's gone or renamed.
pub fn clip_now<'a>(project: &'a Project, row: &str, name: &str, frame: i64) -> Option<&'a Clip> {
    project
        .clips
        .iter()
        .filter(|clip| kind_of(project, clip) == Some(row) && name_of(project, clip) == name)
        .min_by_key(|clip| {
            (clip.start - frame)
                .max(frame - clip.end().saturating_sub(1))
                .max(0)
        })
}

/// The version's timeline file, or `None` when there's nothing to draw (an export whose edit isn't known any more).
pub fn file(project: &Project) -> Option<Vec<u8>> {
    let fps = project.fps();
    #[allow(clippy::cast_possible_truncation)]
    let ms = |frame: i64| (frame as f64 / fps * 1000.0).round() as i64;
    let mut rows: Vec<Vec<Value>> = vec![Vec::new(); ROWS.len()];
    let mut covers = Vec::new();
    let mut clips: Vec<&Clip> = project.clips.iter().collect();
    clips.sort_by_key(|clip| (clip.start, std::cmp::Reverse(clip.end())));
    for clip in clips {
        let Some(kind) = kind_of(project, clip) else {
            continue;
        };
        let (start, end) = (ms(clip.start), ms(clip.end()));
        if end <= start {
            continue;
        }
        let name = name_of(project, clip);
        let level = project
            .tracks
            .iter()
            .position(|track| track.id == clip.track)
            .filter(|_| PICTURES.contains(&kind));
        let block = level.map_or_else(
            || json!([start, end, name]),
            |level| json!([start, end, name, level]),
        );
        if kind == "cover" {
            covers.push(block);
        } else if let Some(row) = ROWS
            .iter()
            .position(|one| *one == kind)
            .and_then(|at| rows.get_mut(at))
        {
            row.push(block);
        }
    }
    if rows.iter().all(Vec::is_empty) {
        return None;
    }
    let rows: Vec<Value> = ROWS
        .iter()
        .zip(rows)
        .filter(|(_, blocks)| !blocks.is_empty())
        .map(|(kind, blocks)| json!({ "kind": kind, "blocks": blocks }))
        .collect();
    let mut out = json!({ "rows": rows });
    if let (false, Some(out)) = (covers.is_empty(), out.as_object_mut()) {
        out.insert("covers".to_owned(), json!(covers));
    }
    serde_json::to_vec(&out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_carries_what_its_video_shows_by_kind() {
        let mut project = Project::new("one".into(), "one".into(), Default::default());
        let (width, height) = (project.settings.width, project.settings.height);
        project.tracks = serde_json::from_value(json!([
            { "id": "v1", "kind": "video" }, { "id": "off", "kind": "video", "hidden": true },
            { "id": "subs", "kind": "video", "subtitles": true },
            { "id": "v2", "kind": "video" },
            { "id": "a1", "kind": "audio" }, { "id": "mute", "kind": "audio", "muted": true },
        ]))
        .expect("tracks");
        let media = |id: &str, kind: &str, extra: Value| {
            let mut one = json!({ "id": id, "name": format!("{id} name"), "path": "/home/me/private.mp4", "kind": kind, "duration": 60 });
            one.as_object_mut()
                .expect("media")
                .extend(extra.as_object().expect("extra").clone());
            serde_json::from_value(one).expect("media")
        };
        project.media = vec![
            media("cam", "video", json!({})),
            media("card", "video", json!({ "effect": "card" })),
            media("song", "audio", json!({ "library": "music" })),
            media("hit", "audio", json!({ "library": "sfx" })),
        ];
        let fps = project.fps();
        #[allow(clippy::cast_possible_truncation)]
        let second = fps.round() as i64;
        let mut clip = |kind: &str, track: &str, at: i64, extra: Value| {
            let id = format!("c{}", project.clips.len());
            let mut one = json!({ "type": kind, "id": id, "track": track, "start": at * second, "duration": second });
            one.as_object_mut()
                .expect("clip")
                .extend(extra.as_object().expect("extra").clone());
            project
                .clips
                .push(serde_json::from_value(one).expect("clip"));
        };
        clip(
            "video",
            "v1",
            1,
            json!({ "media": "cam", "name": "Cut-in 2 · Street" }),
        );
        clip("video", "v1", 0, json!({ "media": "cam" }));
        clip(
            "video",
            "v1",
            2,
            json!({ "media": "card", "name": "Speed card · c12" }),
        );
        clip(
            "video",
            "off",
            2,
            json!({ "media": "cam", "name": "An unused take" }),
        );
        clip("text", "subs", 0, json!({ "text": "Hello" }));
        clip("text", "v2", 0, json!({ "text": "TWO\n  WEEKS EARLIER" }));
        clip(
            "adjustment",
            "v1",
            0,
            json!({ "name": "A face", "blur": { "radius": 30, "width": width / 4, "height": height / 4 } }),
        );
        clip("adjustment", "v1", 1, json!({ "name": "Grade" }));
        clip("audio", "a1", 0, json!({ "media": "cam" }));
        clip(
            "audio",
            "a1",
            1,
            json!({ "media": "hit", "name": "Voice-over 1" }),
        );
        clip("audio", "a1", 2, json!({ "media": "song" }));
        clip("audio", "a1", 2, json!({ "media": "hit" }));
        clip("audio", "mute", 2, json!({ "media": "song" }));
        let sent = file(&project).expect("a timeline");
        assert_eq!(
            serde_json::from_slice::<Value>(&sent).expect("json"),
            json!({ "rows": [
                { "kind": "graphics", "blocks": [[2000, 3000, "Speed card", 0]] },
                { "kind": "captions", "blocks": [[0, 1000, "TWO WEEKS EARLIER", 3]] },
                { "kind": "cutins", "blocks": [[1000, 2000, "Cut-in 2 · Street", 0]] },
                { "kind": "footage", "blocks": [[0, 1000, "cam name", 0]] },
                { "kind": "looks", "blocks": [[1000, 2000, "Grade", 0]] },
                { "kind": "footsound", "blocks": [[0, 1000, "cam name"]] },
                { "kind": "voiceover", "blocks": [[1000, 2000, "Voice-over 1"]] },
                { "kind": "music", "blocks": [[2000, 3000, "song name"]] },
                { "kind": "sfx", "blocks": [[2000, 3000, "hit name"]] },
            ] })
        );
        // The same block found in the edit again, by its row and name.
        let card = clip_now(&project, "graphics", "Speed card", 0).expect("the card");
        assert_eq!(card.start, 2 * second);
        assert!(clip_now(&project, "graphics", "A card since removed", 0).is_none());
        project.clips.clear();
        assert!(file(&project).is_none());
    }
}
