//! Gunfire, lowered by itself (Sphe, Dec 22: "I think the lowered clips probably do sound right"): when an agent's turn
//! that changed the edit ends (turn_end.rs), and in `finish_edit`, each shot heard in the footage's and the recordings'
//! sound is played 30 dB quieter, from just before its attack until it has rung out, and a burst as one stretch, so no
//! echo jumps back up between shots. The words around it, the picture and the file stay as they are.
//!
//! Which sounds are gunfire is `edit_engine::gunfire`'s to say, with the transcript's own gunfire tags. Only what's sure
//! is lowered here; `lower_gunfire`, the agent's tool, says what else may be, lowers a shot a person points at, and
//! keeps one loud where they want it: a "gunfire kept" marker on the file, which every later run respects.
//!
//! Like the house words' pass it only adds, an edit already right is left alone, and the person reads one line of it,
//! only when it did something. A file is gone over once, in the background as it's imported; one not done yet is
//! waited on for `WAIT` at most, and left for the next turn after that.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edit_core::{Clip, ClipContent, Lowered, Marker, Media, Project};
use edit_engine::gunfire::Shot;
use serde_json::{json, Value};

use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::stable_stringify;
use crate::mcp::tools::common::{blocking, live};
use crate::transcribe::Transcript;
use crate::App;

const ORIGIN: &str = "gunfire";
/// The marker on a file where its gunfire stays as loud as it was recorded.
pub const KEPT: &str = "gunfire kept";
/// How much quieter a shot plays: still heard, under the voices.
const DOWN: f64 = -30.0;
/// Down this long before the attack's first millisecond (the ramp before that is `LOWER_SECONDS`).
const BEFORE: f64 = 0.003;
/// A shot's ringing is given this much more, and the sound isn't brought back up between two for less than this.
const AFTER: f64 = 0.2;
const TOGETHER: f64 = 0.5;
/// How long files still being gone over are waited for, all of them together.
const WAIT: Duration = Duration::from_secs(90);
/// A span a person points at with no attack in it is lowered whole, up to this long (seconds).
const POINTED: f64 = 15.0;

/// A stretch of a file's gunfire: what's lowered, in its seconds.
#[derive(Clone, Debug, PartialEq)]
struct Stretch {
    from: f64,
    to: f64,
    shots: Vec<f64>,
    sure: bool,
    score: f32,
    /// A person wants it as loud as it was.
    kept: bool,
}

/// The gunfire a clip plays.
#[derive(Clone, Debug)]
struct Heard {
    clip: String,
    media: String,
    /// The file its markers are on (a cleaned sound's footage).
    source: String,
    stretches: Vec<Stretch>,
}

/// Shots lowered, and in how many clips.
#[derive(Debug, Default, PartialEq)]
pub struct Passed {
    pub shots: usize,
    pub places: Vec<Value>,
}

impl Passed {
    /// "Lowered 14 gunshots in the footage's sound."
    pub fn line(&self) -> String {
        let shots = if self.shots == 1 {
            "a gunshot".to_owned()
        } else {
            format!("{} gunshots", self.shots)
        };
        format!("Lowered {shots} in the footage's sound.")
    }

    /// As `finish_edit` answers it.
    pub fn said(&self) -> Value {
        json!({ "shots": self.shots, "lowered": self.places, "line": self.line() })
    }
}

/// Whether a transcript's sound is gunfire ("gunshots", "gunfire", "shots fired").
fn is_gunfire(label: &str) -> bool {
    let label = label.to_lowercase();
    [
        "gunshot",
        "gun shot",
        "gunfire",
        "shots fired",
        "shots firing",
    ]
    .iter()
    .any(|word| label.contains(word))
}

/// The clips gone over: the footage's sound and recordings, never the narration.
fn sounds(project: &Project) -> Vec<(&Clip, &Media)> {
    crate::house_pass::heard_sound(project, project.duration().max(1))
        .into_iter()
        .filter(|(_, narration)| !narration)
        .filter_map(|(clip, _)| Some((clip, project.media(clip.media_id()?)?)))
        .collect()
}

/// The source seconds a clip plays.
#[allow(clippy::cast_precision_loss)]
fn played(clip: &Clip, fps: f64) -> Option<(f64, f64, f64)> {
    match &clip.content {
        ClipContent::Audio {
            source_in, speed, ..
        } => Some((
            *source_in,
            source_in + clip.duration as f64 / fps * speed,
            *speed,
        )),
        _ => None,
    }
}

/// A burst's shots as stretches to lower.
fn stretches(shots: &[Shot], sure: bool) -> Vec<Stretch> {
    let mut out: Vec<Stretch> = Vec::new();
    for shot in shots {
        let (from, to) = ((shot.at - BEFORE).max(0.0), shot.to + AFTER);
        match out.last_mut() {
            Some(last) if from - last.to < TOGETHER => {
                last.to = last.to.max(to);
                last.shots.push(shot.at);
                last.score = last.score.max(shot.score);
            }
            _ => out.push(Stretch {
                from,
                to,
                shots: vec![shot.at],
                sure,
                score: shot.score,
                kept: false,
            }),
        }
    }
    out
}

/// The gunfire each clip plays, sure or not. `shots_of`: a file's, None when it hasn't been gone over; `words_of`: its
/// transcript, when there is one.
fn found(
    project: &Project,
    shots_of: impl Fn(&Media) -> Option<Arc<Vec<Shot>>>,
    words_of: impl Fn(&Media) -> Option<Arc<Transcript>>,
) -> Vec<Heard> {
    let fps = project.fps();
    let mut files: HashMap<&str, Vec<Stretch>> = HashMap::new();
    let mut out = Vec::new();
    for (clip, media) in sounds(project) {
        let Some((from, to, _)) = played(clip, fps) else {
            continue;
        };
        let source = crate::captions_core::sound_source(project, media);
        let all = files.entry(media.id.as_str()).or_insert_with(|| {
            let Some(shots) = shots_of(media) else {
                return Vec::new();
            };
            let tagged: Vec<(f64, f64)> = words_of(source).map_or_else(Vec::new, |words| {
                let gunfire = words.events.iter().filter(|event| is_gunfire(&event.label));
                gunfire.map(|event| (event.start, event.end)).collect()
            });
            let mut all: Vec<Stretch> = edit_engine::gunfire::bursts(&shots, &tagged)
                .iter()
                .flat_map(|burst| stretches(&burst.shots, burst.sure))
                .collect();
            for stretch in &mut all {
                stretch.kept = source.markers.iter().any(|marker| {
                    marker.name == KEPT && (stretch.from..=stretch.to).contains(&marker.time)
                });
            }
            all
        });
        let stretches: Vec<Stretch> = all
            .iter()
            .filter(|stretch| stretch.from < to && stretch.to > from)
            .cloned()
            .collect();
        if !stretches.is_empty() {
            out.push(Heard {
                clip: clip.id.clone(),
                media: media.id.clone(),
                source: source.id.clone(),
                stretches,
            });
        }
    }
    out
}

fn hundredths(seconds: f64) -> f64 {
    (seconds * 100.0).round() / 100.0
}

/// Where a stretch plays, in timeline seconds, and how many of its shots.
#[allow(clippy::cast_precision_loss)]
fn place(clip: &Clip, fps: f64, stretch: &Stretch) -> Option<(f64, f64, usize)> {
    let (from, to, speed) = played(clip, fps)?;
    let at = |source: f64| clip.start as f64 / fps + (source.clamp(from, to) - from) / speed;
    let shots = stretch
        .shots
        .iter()
        .filter(|shot| (from..to).contains(*shot))
        .count();
    Some((at(stretch.from), at(stretch.to), shots))
}

fn said(clip: &Clip, fps: f64, stretch: &Stretch) -> Option<Value> {
    let (start, end, shots) = place(clip, fps, stretch)?;
    Some(
        json!({ "clip": clip.id, "start": hundredths(start), "end": hundredths(end), "shots": shots }),
    )
}

/// Lowers the sure gunfire not lowered yet, nor kept loud; what it did.
fn apply(project: &mut Project, heard: &[Heard]) -> Passed {
    let fps = project.fps();
    let mut out = Passed::default();
    for one in heard {
        let Some(clip) = project.clips.iter_mut().find(|clip| clip.id == one.clip) else {
            continue;
        };
        let was = clip.clone();
        let ClipContent::Audio { media, lowered, .. } = &mut clip.content else {
            continue;
        };
        // A clip changed since it was gone over (another file in it) waits for the next turn's pass.
        if *media != one.media {
            continue;
        }
        for stretch in one.stretches.iter().filter(|one| one.sure && !one.kept) {
            let there = |had: &Lowered| had.from < stretch.to && had.to > stretch.from;
            if lowered.iter().any(there) {
                continue;
            }
            // Only the ringing of a shot before the cut: nothing to count, but no louder for it.
            lowered.push(of(stretch, DOWN));
            out.shots += place(&was, fps, stretch).map_or(0, |(_, _, shots)| shots);
            out.places.extend(said(&was, fps, stretch));
        }
        lowered.sort_by(|a, b| a.from.total_cmp(&b.from));
    }
    out
}

/// To the millisecond, as the times are heard.
fn of(stretch: &Stretch, db: f64) -> Lowered {
    let thousandths = |seconds: f64| (seconds * 1000.0).round() / 1000.0;
    Lowered {
        from: thousandths(stretch.from),
        to: thousandths(stretch.to),
        db,
    }
}

/// Goes over a file for gunfire in the background, once; false when it couldn't be lately.
fn start(path: &str, name: &str) -> bool {
    let file = PathBuf::from(path);
    crate::checks::reading::start(format!("gunfire/{path}"), name, move || {
        edit_engine::gunfire::shots(&file).map(drop)
    })
}

/// A file just imported: gone over behind it, so the edit it's cut into finds it done.
pub fn warm(media: &Media) {
    if crate::ears::speech(media) && crate::checks::reading::readable(media) {
        start(&media.path, &media.name);
    }
}

/// The gunfire the edit plays, its files gone over first (for `WAIT` at most); and the names of those not done.
async fn listen(
    app: &Arc<App>,
    project: &Arc<Project>,
) -> Result<(Vec<Heard>, Vec<String>), String> {
    let until = Instant::now() + WAIT;
    let waiting = loop {
        let project = Arc::clone(project);
        let waiting = blocking(move || {
            let files: BTreeMap<&str, &Media> = sounds(&project)
                .into_iter()
                .map(|(_, media)| (media.path.as_str(), media))
                .collect();
            Ok(files
                .into_values()
                .filter(|media| edit_engine::gunfire::known(Path::new(&media.path)).is_none())
                .filter(|media| crate::checks::reading::readable(media))
                .filter(|media| start(&media.path, &media.name))
                .map(|media| media.name.clone())
                .collect::<Vec<String>>())
        })
        .await?;
        if waiting.is_empty() || Instant::now() >= until {
            break waiting;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let (own, project) = (Arc::clone(app), Arc::clone(project));
    let heard = blocking(move || {
        let words = crate::checks::heard(&own, &project);
        Ok(found(
            &project,
            |media| edit_engine::gunfire::known(Path::new(&media.path)),
            |media| words.get(&media.id).map(Arc::clone),
        ))
    })
    .await?;
    Ok((heard, waiting))
}

/// Lowers the gunfire over the whole timeline: what it did, or None when the edit was already right (nothing saved).
pub async fn pass(app: &Arc<App>, id: &str) -> Result<Option<Passed>, String> {
    let Some(live) = app.store.get(id) else {
        return Ok(None);
    };
    let (heard, _) = listen(app, &live.project).await?;
    // Tried on a copy first: an edit already right is never saved again.
    if heard.is_empty()
        || apply(&mut (*live.project).clone(), &heard)
            .places
            .is_empty()
    {
        return Ok(None);
    }
    let (_, passed) = app
        .store
        .update(id, ORIGIN, |edited| Ok(apply(edited, &heard)))?;
    Ok((!passed.places.is_empty()).then_some(passed))
}

/// What `lower_gunfire` was asked: over timeline seconds, and whether a span was given.
struct Asked {
    from: f64,
    to: f64,
    pointed: bool,
    db: f64,
}

/// The stretches of `heard` that play inside what was asked, by clip.
fn inside(project: &Project, heard: &[Heard], asked: &Asked) -> Vec<(Heard, Stretch)> {
    let fps = project.fps();
    let mut out = Vec::new();
    for one in heard {
        let Some(clip) = project.clip(&one.clip) else {
            continue;
        };
        for stretch in &one.stretches {
            let plays = place(clip, fps, stretch)
                .is_some_and(|(start, end, _)| start < asked.to && end > asked.from);
            if plays {
                out.push((one.clone(), stretch.clone()));
            }
        }
    }
    out
}

/// Lowers what a person asked for: the sure gunfire, or in a span they point at, every attack in it, or all of it when
/// there's none. What it lowered, as timeline stretches.
fn lower(project: &mut Project, heard: &[Heard], asked: &Asked) -> Result<Vec<Value>, String> {
    let fps = project.fps();
    let mut chosen: Vec<(String, String, Stretch)> = inside(project, heard, asked)
        .into_iter()
        .filter(|(_, stretch)| asked.pointed || (stretch.sure && !stretch.kept))
        .map(|(one, stretch)| (one.clip, one.source, stretch))
        .collect();
    if chosen.is_empty() && asked.pointed {
        if asked.to - asked.from > POINTED {
            return Err(format!(
                "no gunfire was heard between {:.2}s and {:.2}s; give the shot's own start and end (at most {POINTED:.0} s) to lower it anyway",
                asked.from, asked.to
            ));
        }
        for (clip, media) in sounds(project) {
            let Some((from, to, speed)) = played(clip, fps) else {
                continue;
            };
            #[allow(clippy::cast_precision_loss)]
            let source = |at: f64| from + (at - clip.start as f64 / fps) * speed;
            let (from, to) = (source(asked.from).max(from), source(asked.to).min(to));
            if from < to {
                let stretch = Stretch {
                    from,
                    to,
                    shots: Vec::new(),
                    sure: true,
                    score: 0.0,
                    kept: false,
                };
                let source = crate::captions_core::sound_source(project, media);
                chosen.push((clip.id.clone(), source.id.clone(), stretch));
            }
        }
        if chosen.is_empty() {
            return Err("no footage or recording plays there".to_owned());
        }
    }
    let mut out = Vec::new();
    for (id, source, stretch) in chosen {
        // Asked for by name, it's no longer kept loud.
        if let Some(media) = project.media.iter_mut().find(|media| media.id == source) {
            media.markers.retain(|marker| {
                marker.name != KEPT || !(stretch.from..=stretch.to).contains(&marker.time)
            });
        }
        let Some(clip) = project.clips.iter_mut().find(|clip| clip.id == id) else {
            continue;
        };
        out.extend(said(clip, fps, &stretch));
        if let ClipContent::Audio { lowered, .. } = &mut clip.content {
            lowered.retain(|had| had.to <= stretch.from || had.from >= stretch.to);
            lowered.push(of(&stretch, asked.db));
            lowered.sort_by(|a, b| a.from.total_cmp(&b.from));
        }
    }
    Ok(out)
}

/// Brings gunfire back to how loud it was recorded, and marks it so: where, as timeline stretches.
fn keep(project: &mut Project, heard: &[Heard], asked: &Asked) -> Vec<Value> {
    let fps = project.fps();
    let mut marks: Vec<(String, f64)> = Vec::new();
    let mut out = Vec::new();
    for (one, stretch) in inside(project, heard, asked) {
        if let Some(clip) = project.clip(&one.clip) {
            out.extend(said(clip, fps, &stretch));
        }
        marks.push((one.source, (stretch.from + stretch.to) / 2.0));
    }
    for clip in &mut project.clips {
        let Some((from, _, speed)) = played(clip, fps) else {
            continue;
        };
        #[allow(clippy::cast_precision_loss)]
        let source = |at: f64| from + (at - clip.start as f64 / fps) * speed;
        let (from, to) = (source(asked.from), source(asked.to));
        let was = clip.clone();
        if let ClipContent::Audio { lowered, .. } = &mut clip.content {
            for had in lowered.extract_if(.., |had| had.to > from && had.from < to) {
                // One lowered by hand, where no shot was heard.
                let known = heard
                    .iter()
                    .filter(|one| one.clip == was.id)
                    .flat_map(|one| &one.stretches)
                    .any(|one| one.from < had.to && one.to > had.from);
                if !known {
                    let stretch = Stretch {
                        from: had.from,
                        to: had.to,
                        shots: Vec::new(),
                        sure: true,
                        score: 0.0,
                        kept: false,
                    };
                    out.extend(said(&was, fps, &stretch));
                }
            }
        }
    }
    for (id, time) in marks {
        let Some(media) = project.media.iter_mut().find(|media| media.id == id) else {
            continue;
        };
        let there = |marker: &Marker| marker.name == KEPT && (marker.time - time).abs() < 0.001;
        if !media.markers.iter().any(there) {
            media.markers.push(Marker {
                time: (time * 1000.0).round() / 1000.0,
                name: KEPT.to_owned(),
                note: String::new(),
            });
            media.markers.sort_by(|a, b| a.time.total_cmp(&b.time));
        }
    }
    out
}

/// The agent's `lower_gunfire`.
#[allow(clippy::cast_precision_loss)]
pub async fn lower_gunfire(call: ToolCall) -> Answer {
    let found = live(&call.app, &call.project)?;
    let end = found.project.duration() as f64 / found.project.fps();
    let (start, stop) = (call.number("start"), call.number("end"));
    let asked = Asked {
        from: start.unwrap_or(0.0),
        to: stop.unwrap_or(end),
        pointed: start.is_some() && stop.is_some(),
        db: call.number("db").unwrap_or(DOWN),
    };
    if asked.from >= asked.to {
        return Err("the span is empty".into());
    }
    if !(-60.0..0.0).contains(&asked.db) {
        return Err("db is how much quieter: from -60 up to just under 0".into());
    }
    let (heard, waiting) = listen(&call.app, &found.project).await?;
    let loud = call.flag("keep") == Some(true);
    let change = |project: &mut Project| {
        if loud {
            Ok(keep(project, &heard, &asked))
        } else {
            lower(project, &heard, &asked)
        }
    };
    // Tried on a copy first: an edit already as asked is never saved again.
    let mut tried = (*found.project).clone();
    let mut done = change(&mut tried)?;
    let same =
        |a: &Project, b: &Project| serde_json::to_value(a).ok() == serde_json::to_value(b).ok();
    let mut live = found;
    if !same(&live.project, &tried) {
        (live, done) = call
            .app
            .store
            .update(&call.project, crate::mcp::ORIGIN, change)?;
    }
    let fps = live.project.fps();
    let may_be: Vec<Value> = inside(&live.project, &heard, &asked)
        .into_iter()
        .filter(|(_, stretch)| !stretch.sure && !asked.pointed)
        .filter_map(|(one, stretch)| {
            let mut said = said(live.project.clip(&one.clip)?, fps, &stretch)?;
            said.as_object_mut()?.insert(
                "sounds_like_gunfire".to_owned(),
                json!(hundredths(f64::from(stretch.score))),
            );
            Some(said)
        })
        .collect();
    let mut summary = json!({ "rev": live.rev });
    if let Some(fields) = summary.as_object_mut() {
        let named = if loud { "kept_loud" } else { "lowered" };
        fields.insert(named.to_owned(), json!(done));
        if !may_be.is_empty() {
            fields.insert("may_be_gunfire".to_owned(), json!(may_be));
        }
        if !waiting.is_empty() {
            fields.insert("still_listening_to".to_owned(), json!(waiting));
        }
    }
    Ok(text(stable_stringify(&summary)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 s of bodycam from its 100th second, a recording, narration, and a cut-in's sound effect.
    fn edit() -> Project {
        serde_json::from_value(json!({
            "version": 1, "id": "p", "name": "The standoff", "next_id": 10,
            "settings": { "width": 1920, "height": 1080, "fps": 30 },
            "tracks": [{ "id": "v1", "kind": "video" }, { "id": "a1", "kind": "audio" }, { "id": "a2", "kind": "audio" }],
            "media": [
                { "id": "m", "name": "bodycam", "path": "/b.mp4", "kind": "video", "duration": 600.0, "has_audio": true },
                { "id": "t", "name": "take", "path": "/t.mp3", "kind": "audio", "duration": 2.0, "has_audio": true },
            ],
            "clips": [
                { "id": "a", "type": "audio", "track": "a1", "start": 300, "duration": 300, "media": "m", "source_in": 100.0 },
                { "id": "vo", "type": "audio", "track": "a2", "start": 0, "duration": 60, "media": "t", "source_in": 0.0, "name": "Voice-over" },
            ],
        }))
        .unwrap()
    }

    fn shot(at: f64, score: f32) -> Shot {
        Shot {
            at,
            to: at + 0.1,
            score,
            strong: true,
        }
    }

    /// Three shots (two close, one a second later), one that may be, and three past the clip's end.
    fn shots(media: &Media) -> Option<Arc<Vec<Shot>>> {
        let bodycam = vec![
            shot(102.0, 0.5),
            shot(102.3, 0.5),
            shot(103.5, 0.5),
            shot(108.0, 0.12),
            shot(300.0, 0.5),
            shot(300.5, 0.5),
            shot(301.0, 0.5),
        ];
        (media.id == "m").then(|| Arc::new(bodycam))
    }

    fn all(project: &Project) -> Vec<Heard> {
        found(project, shots, |_| None)
    }

    fn lowered(project: &Project) -> Vec<(f64, f64, f64)> {
        match &project.clip("a").unwrap().content {
            ClipContent::Audio { lowered, .. } => lowered
                .iter()
                .map(|one| (one.from, one.to, one.db))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn asked(from: f64, to: f64, pointed: bool) -> Asked {
        Asked {
            from,
            to,
            pointed,
            db: DOWN,
        }
    }

    const BURSTS: [(f64, f64, f64); 2] = [(101.997, 102.6, -30.0), (103.497, 103.8, -30.0)];

    #[test]
    fn sure_gunfire_is_lowered_once_a_burst_as_one_stretch() {
        let mut project = edit();
        let passed = apply(&mut project, &all(&edit()));
        assert_eq!(lowered(&project), BURSTS);
        assert_eq!(passed.shots, 3);
        assert_eq!(passed.line(), "Lowered 3 gunshots in the footage's sound.");
        assert_eq!(
            passed.said()["lowered"][0],
            json!({ "clip": "a", "start": 12.0, "end": 12.6, "shots": 2 })
        );
        assert!(project.validate().is_ok());
        let heard = all(&project);
        assert_eq!(apply(&mut project, &heard), Passed::default());
    }

    #[test]
    fn a_tagged_lone_shot_is_lowered_and_a_muted_word_there_doesnt_stop_it() {
        let words = Transcript {
            events: vec![crate::transcribe::SoundEvent {
                start: 107.5,
                end: 108.5,
                label: "Gunshot".into(),
            }],
            ..Transcript::default()
        };
        let words = Arc::new(words);
        let mut project = edit();
        if let ClipContent::Audio { mutes, .. } = &mut project.clips[0].content {
            mutes.push(edit_core::Mute {
                from: 102.0,
                to: 102.4,
            });
        }
        let heard = found(&project, shots, |_| Some(Arc::clone(&words)));
        assert_eq!(apply(&mut project, &heard).shots, 4);
        assert_eq!(lowered(&project).len(), 3);
        assert!(
            is_gunfire("gunshots") && is_gunfire("distant gunfire") && !is_gunfire("door slams")
        );
    }

    #[test]
    fn kept_loud_it_stays_loud_until_asked_for_again() {
        let mut project = edit();
        let heard = all(&project);
        apply(&mut project, &heard);
        let done = keep(&mut project, &heard, &asked(11.0, 13.0, true));
        assert_eq!(
            done,
            [json!({ "clip": "a", "start": 12.0, "end": 12.6, "shots": 2 })]
        );
        assert_eq!(lowered(&project), BURSTS[1..]);
        let heard = all(&project);
        assert_eq!(apply(&mut project, &heard).shots, 0);
        assert!(
            lower(&mut project, &heard, &asked(0.0, 20.0, false))
                .unwrap()
                .len()
                == 1
        );
        assert_eq!(lowered(&project), BURSTS[1..]);
        lower(&mut project, &heard, &asked(11.0, 13.0, true)).unwrap();
        assert_eq!(lowered(&project), BURSTS);
        assert!(project.media[0].markers.is_empty());
    }

    #[test]
    fn a_shot_pointed_at_is_lowered_sure_or_not_heard_at_all() {
        let mut project = edit();
        let heard = all(&project);
        lower(&mut project, &heard, &asked(17.5, 18.5, true)).unwrap();
        assert_eq!(lowered(&project), [(107.997, 108.3, -30.0)]);
        // Nothing was heard at 15 s: the span itself, on the footage only.
        let quieter = Asked {
            db: -12.0,
            ..asked(15.0, 15.4, true)
        };
        lower(&mut project, &heard, &quieter).unwrap();
        assert_eq!(lowered(&project)[0], (105.0, 105.4, -12.0));
        assert!(lower(&mut project, &heard, &asked(0.5, 1.0, true)).is_err());
        assert!(lower(&mut project, &[], &asked(10.0, 20.0, false))
            .unwrap()
            .is_empty());
        let back = keep(&mut project, &heard, &asked(14.0, 16.0, true));
        assert_eq!(
            back,
            [json!({ "clip": "a", "start": 15.0, "end": 15.4, "shots": 0 })]
        );
        assert_eq!(lowered(&project).len(), 1);
    }

    #[test]
    fn a_file_changed_since_it_was_heard_waits() {
        let mut project = edit();
        let heard = all(&project);
        if let ClipContent::Audio { media, .. } = &mut project.clips[0].content {
            *media = "t".into();
        }
        assert_eq!(apply(&mut project, &heard), Passed::default());
    }
}
