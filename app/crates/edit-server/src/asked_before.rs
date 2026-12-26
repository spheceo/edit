//! What the team asked for on other videos and nobody has made a lesson (Sphe, Dec 26: 187 lessons drafted in two
//! weeks and 2 taught, so the same ask was made again on video after video).
//!
//! Asking didn't help: in 70 chats the agent asked "should I do this on every video?" about 140 times and nobody
//! answered. So an ask that comes back on a second video is kept without asking, and said in a line (Sphe, Dec 26).
//!
//! Each project's agent drafts what might hold (teaching.rs, the draft) but sees only its own draft. So when one
//! drafts a lesson, `draft_teaching`'s answer lists the asks most like it from the other videos of the channel and its
//! group (`note`). Which are really the same ask is the agent's to judge: `alike` only ranks them, by the words they
//! share, a rare word counting more. One that is, it keeps with `teach_drafted`'s `repeats`, naming those videos;
//! `said_on` checks they did ask, and their words go in the lesson's reason. One that goes against what's taught isn't
//! kept: it stays in the draft with why (`DraftLesson::against`), and `edit lessons waiting` lists them all:
//!
//!   GET /api/host/lessons/waiting → {waiting: [{channel, video, project, name, lane, text, said, at, against}]}
//!
//! A lesson the team put away is listed too, so what they said no to doesn't come back by itself.
//!
//! The drafts are read from the cloud (`for_channels`, the lessons export's too) and kept `FRESH`. A draft waits at
//! most `WAIT` for that read (1.5 s for 153 asks) and is saved either way, the read going on behind it for the next.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{stream, StreamExt, TryStreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::agent_library as library;
use crate::http::error::{failed, ApiError, ApiResult};
use crate::skills;
use crate::teaching::{DraftLesson, DRAFT_LANES};
use crate::teaching_read::{day, try_read_draft};
use crate::{diag, App};

/// Drafts read from the cloud at once.
const AT_ONCE: usize = 8;
const FRESH: Duration = Duration::from_secs(600);
const WAIT: Duration = Duration::from_secs(8);
/// The most videos listed for one drafted lesson.
const MOST: usize = 5;
/// How alike two asks are before one is listed (0 nothing shared, 1 the same words). On the team's own 232 asks, the
/// same ask in other words mostly scores 0.2 to 0.7, and unrelated ones up to about 0.2.
const ALIKE: f64 = 0.15;
/// How alike a drafted lesson is to one put away before that's said: nearer, as both are a lesson's words.
const PUT_AWAY: f64 = 0.3;

/// A lesson drafted on one video and never kept.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub project: String,
    pub video: String,
    pub lane: String,
    pub name: String,
    pub text: String,
    pub said: String,
    /// Asked for its own channel alone, not the group's others.
    pub channel_only: bool,
    pub at: u64,
    /// Asked for again and not kept: what's taught that it goes against.
    pub against: Option<String>,
}

/// What's read at once: each channel's asks, and the lessons of theirs the team put away.
#[derive(Default)]
pub(crate) struct Known {
    asks: ByChannel,
    away: Vec<Away>,
}

/// A lesson the team put away.
struct Away {
    lane: String,
    name: String,
    text: String,
}

pub(crate) type ByChannel = HashMap<String, Vec<Asked>>;
/// When it was read, and what was there.
type Read = (Instant, Arc<Known>);

/// The asks last read, by the channels they were read for.
#[derive(Default)]
pub struct AskedBefore {
    kept: Mutex<HashMap<Vec<String>, Read>>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// What was drafted and never kept on each of the channels' videos, newest first.
pub(crate) async fn for_channels(
    app: &Arc<App>,
    channels: &HashSet<String>,
) -> ApiResult<ByChannel> {
    let listed = crate::cloud_projects::list(app).await;
    if let Some(error) = listed.get("error").and_then(Value::as_str) {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("the projects couldn't be listed: {error}"),
        ));
    }
    let there: HashSet<String> = app
        .cloud
        .list("edit/drafts/")
        .await
        .map_err(|error| failed(error.message()))?
        .into_iter()
        .map(|one| one.key)
        .collect();
    let videos: Vec<(String, String, String)> = listed
        .get("projects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = text(row, "id").to_owned();
            let channel = row.pointer("/summary/channel").and_then(Value::as_str)?;
            let drafted = there.contains(&format!("edit/drafts/{id}.json"))
                || crate::teaching::draft_path(app.store.home(), &id).is_file();
            (channels.contains(channel) && drafted)
                .then(|| (id, channel.to_owned(), text(row, "name").to_owned()))
        })
        .collect();
    let read: Vec<(String, Vec<Asked>)> = stream::iter(videos)
        .map(|(id, channel, video)| async move {
            let draft = try_read_draft(app, &id).await?;
            let asked = draft
                .lessons
                .into_iter()
                .map(|one| Asked {
                    project: id.clone(),
                    video: video.clone(),
                    lane: one.lane,
                    name: one.name,
                    text: one.text,
                    said: one.said,
                    channel_only: one.for_.as_deref() == Some("channel"),
                    at: one.at,
                    against: one.against,
                })
                .collect();
            Ok::<_, ApiError>((channel, asked))
        })
        .buffer_unordered(AT_ONCE)
        .try_collect()
        .await?;
    let mut out = ByChannel::new();
    for (channel, asked) in read {
        out.entry(channel).or_default().extend(asked);
    }
    for all in out.values_mut() {
        all.sort_by_key(|one| std::cmp::Reverse(one.at));
    }
    Ok(out)
}

/// Words that say nothing of what an ask is about.
const COMMON: &str = "about above after again also always asked back been before below between both clip clips come does each edit even ever every feel from have here into just keep kept like look looks make makes more most much need needs never next only other over same should some still than that their them then there these they thing things this those through time times under until very video videos want wants were what when where which while will with without your rule used using";

/// The words an ask is about, their endings off ("risers" and "riser" are one).
fn words(said: &str) -> HashSet<String> {
    let common: HashSet<&str> = COMMON.split(' ').collect();
    said.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !common.contains(word))
        .map(|word| {
            ["ing", "es", "ed", "s"]
                .iter()
                .find_map(|end| word.strip_suffix(end).filter(|left| left.len() >= 4))
                .unwrap_or(word)
        })
        .filter(|word| word.len() >= 4)
        .map(str::to_owned)
        .collect()
}

fn about(name: &str, text: &str, said: &str) -> HashSet<String> {
    words(&format!("{name} {text} {said}"))
}

/// How alike two asks' words are, each word weighed.
fn likeness(one: &HashSet<String>, other: &HashSet<String>, weight: &dyn Fn(&str) -> f64) -> f64 {
    let whole = |words: &HashSet<String>| {
        words
            .iter()
            .map(|word| weight(word))
            .sum::<f64>()
            .max(f64::EPSILON)
    };
    let shared: f64 = one.intersection(other).map(|word| weight(word)).sum();
    shared / (whole(one) * whole(other)).sqrt()
}

/// The asks most like `lesson`, the likest first, one for each other video.
fn alike<'a>(lesson: &DraftLesson, others: &[&'a Asked]) -> Vec<&'a Asked> {
    let mine = about(&lesson.name, &lesson.text, &lesson.said);
    let theirs: Vec<(&Asked, HashSet<String>)> = others
        .iter()
        .filter(|one| one.lane == lesson.lane)
        .map(|one| (*one, about(&one.name, &one.text, &one.said)))
        .collect();
    let mut seen: HashMap<&str, f64> = HashMap::new();
    for word in theirs.iter().flat_map(|(_, words)| words) {
        *seen.entry(word).or_default() += 1.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let all = theirs.len() as f64;
    let weight = |word: &str| (all / seen.get(word).unwrap_or(&1.0)).ln_1p();
    let mut scored: Vec<(f64, &Asked)> = theirs
        .iter()
        .map(|(one, words)| (likeness(&mine, words, &weight), *one))
        .filter(|(score, _)| *score >= ALIKE)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut videos = HashSet::new();
    scored
        .into_iter()
        .map(|(_, one)| one)
        .filter(|one| videos.insert(one.project.as_str()))
        .take(MOST)
        .collect()
}

fn short(text: &str, most: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= most {
        return line;
    }
    format!("{}…", line.chars().take(most).collect::<String>())
}

/// What `draft_teaching` adds to its answer; "" when nothing like it was asked for before.
fn said_of(drafted: &[DraftLesson], others: &[&Asked], away: &[Away]) -> String {
    let gone: Vec<String> = drafted
        .iter()
        .flat_map(|lesson| {
            let mine = about(&lesson.name, &lesson.text, "");
            away.iter()
                .filter(move |one| {
                    one.lane == lesson.lane
                        && likeness(&mine, &about(&one.name, &one.text, ""), &|_| 1.0) >= PUT_AWAY
                })
                .map(|one| {
                    format!(
                        "- {}: like {}, put away: {}",
                        lesson.name,
                        one.name,
                        short(&one.text, 220)
                    )
                })
        })
        .collect();
    let gone = if gone.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nPUT AWAY BY THE TEAM: where what you drafted says the same, it isn't kept as a repeat, only when they plainly tell you to:\n{}",
            gone.join("\n")
        )
    };
    let lines: Vec<String> = drafted
        .iter()
        .filter_map(|lesson| {
            let found = alike(lesson, others);
            (!found.is_empty()).then(|| {
                let asks: Vec<String> = found
                    .iter()
                    .map(|one| {
                        format!(
                            "  - {} \"{}\" ({}): {} They said: \"{}\"",
                            one.project,
                            short(&one.video, 70),
                            day(one.at).get(..10).unwrap_or_default(),
                            short(&one.text, 220),
                            short(&one.said, 160)
                        )
                    })
                    .collect();
                format!("- {}:\n{}", lesson.name, asks.join("\n"))
            })
        })
        .collect();
    if lines.is_empty() {
        return gone;
    }
    format!(
        "\n\nASKED FOR ON OTHER VIDEOS, and never kept (the nearest by their words: some may be a different ask, so judge each):\n{}\nWhere one is the same ask as what you just drafted and no lesson says it yet, keep yours now without asking: teach_drafted with repeats, its name and those videos' ids.{gone}",
        lines.join("\n")
    )
}

/// The channel and those it shares its group with.
fn together(app: &App, channel: &str) -> Vec<String> {
    let mut all: Vec<String> = app
        .channels
        .group_of(channel)
        .as_ref()
        .and_then(|group| group.get("channels"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    all.push(channel.to_owned());
    all.sort();
    all.dedup();
    all
}

/// The lessons of the channels and their group that the team put away, of every kind of work. None when they can't be read: that only leaves
/// a repeat unmarked.
async fn put_away(app: &App, channels: &[String]) -> Vec<Away> {
    let places: HashSet<String> = channels
        .iter()
        .flat_map(|channel| {
            DRAFT_LANES
                .iter()
                .flat_map(move |lane| skills::places_of(channel, lane))
        })
        .collect();
    let items = library::list(app, "skill", true).await.unwrap_or_default();
    let away = items.into_iter().filter_map(|one| {
        let place = library::own_place_of(&one.key).filter(|place| places.contains(*place))?;
        let (_, lane) = crate::channels::lane_of(place)?;
        one.archived.then_some((lane, one))
    });
    stream::iter(away)
        .map(|(lane, one)| async move {
            let version = skills::current(app, &one).await.ok()??;
            Some(Away {
                lane,
                name: one.name,
                text: version.text?,
            })
        })
        .buffer_unordered(AT_ONCE)
        .filter_map(|one| async { one })
        .collect()
        .await
}

/// What the other videos asked for, being read (or read already).
pub(crate) enum Reading {
    There(Arc<Known>),
    Coming(tokio::task::JoinHandle<Option<Arc<Known>>>),
    Off,
}

/// Starts reading what the channel's other videos asked for, unless it was read just now.
pub(crate) fn begin(app: &Arc<App>, channel: &str) -> Reading {
    if !app.cloud.enabled() {
        return Reading::Off;
    }
    let channels = together(app, channel);
    if let Some((at, known)) = app.asked_before.kept.lock().get(&channels) {
        if at.elapsed() < FRESH {
            return Reading::There(Arc::clone(known));
        }
    }
    let app = Arc::clone(app);
    Reading::Coming(tokio::spawn(async move {
        let from = Instant::now();
        let wanted = channels.iter().cloned().collect();
        let (asks, away) = tokio::join!(for_channels(&app, &wanted), put_away(&app, &channels));
        match asks {
            Ok(asks) => {
                diag::info(
                    "teaching",
                    &format!(
                        "read {} asks from other videos in {} ms",
                        asks.values().map(Vec::len).sum::<usize>(),
                        from.elapsed().as_millis()
                    ),
                );
                let known = Arc::new(Known { asks, away });
                app.asked_before
                    .kept
                    .lock()
                    .insert(channels, (Instant::now(), Arc::clone(&known)));
                Some(known)
            }
            Err(error) => {
                diag::warn(
                    "teaching",
                    &format!("what other videos asked for: {}", error.message),
                );
                None
            }
        }
    }))
}

impl Reading {
    async fn done(self) -> Option<Arc<Known>> {
        match self {
            Self::There(known) => Some(known),
            Self::Coming(reading) => tokio::time::timeout(WAIT, reading).await.ok()?.ok()?,
            Self::Off => None,
        }
    }
}

impl Known {
    /// The asks of the videos other than `project` that hold for `channel`.
    fn others(&self, project: &str, channel: &str) -> Vec<&Asked> {
        self.asks
            .iter()
            .flat_map(|(of, all)| all.iter().map(move |one| (of, one)))
            .filter(|(of, one)| {
                one.project != project && (of.as_str() == channel || !one.channel_only)
            })
            .map(|(_, one)| one)
            .collect()
    }
}

/// What the channel's other videos asked for that's like what `project` just drafted, for the agent; "" when nothing
/// is, or it can't be read now.
pub(crate) async fn note(
    reading: Reading,
    project: &str,
    channel: &str,
    drafted: &[DraftLesson],
) -> String {
    if drafted.is_empty() {
        return String::new();
    }
    let Some(known) = reading.done().await else {
        return String::new();
    };
    said_of(drafted, &known.others(project, channel), &known.away)
}

/// The reason `lesson` is kept for when it was asked for on `videos` too, in the words said on each. An error when one
/// of them never asked for anything like it.
pub(crate) async fn said_on(
    app: &Arc<App>,
    project: &str,
    channel: &str,
    lesson: &DraftLesson,
    videos: &[String],
) -> Result<String, String> {
    let known = begin(app, channel).done().await.ok_or(
        "what the other videos asked for can't be read now: leave it in the draft, and go on",
    )?;
    repeated(lesson, &known.others(project, channel), videos)
}

fn repeated(lesson: &DraftLesson, others: &[&Asked], videos: &[String]) -> Result<String, String> {
    let mut said = vec![format!("on this one: \"{}\"", lesson.said.trim())];
    let mut counted = HashSet::new();
    for video in videos.iter().filter(|video| counted.insert(video.as_str())) {
        let theirs: Vec<&Asked> = others
            .iter()
            .filter(|one| one.project == *video)
            .copied()
            .collect();
        let one = alike(lesson, others)
            .into_iter()
            .find(|one| one.project == *video)
            .or_else(|| theirs.iter().find(|one| one.name == lesson.name).copied())
            .ok_or_else(|| {
                format!("{video} asked for nothing like it: name the videos draft_teaching listed")
            })?;
        said.push(format!(
            "on \"{}\" ({}): \"{}\"",
            short(&one.video, 70),
            day(one.at).get(..10).unwrap_or_default(),
            short(&one.said, 300)
        ));
    }
    if said.len() < 2 {
        return Err("repeats takes the ids of the other videos it was asked for on".to_owned());
    }
    Ok(format!(
        "Asked for on {} videos: {}",
        said.len(),
        said.join("; ")
    ))
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/api/host/lessons/waiting", get(waiting_route))
}

/// What was asked for again and goes against what's taught, on every channel, newest first.
async fn waiting_route(State(app): State<Arc<App>>) -> ApiResult<Json<Value>> {
    let titles: HashMap<String, String> = crate::channels::list(&app, false)
        .await?
        .iter()
        .map(|one| (text(one, "key").to_owned(), text(one, "title").to_owned()))
        .collect();
    let asks = for_channels(&app, &titles.keys().cloned().collect()).await?;
    let mut waiting: Vec<(u64, Value)> = asks
        .iter()
        .flat_map(|(channel, all)| all.iter().map(move |one| (channel, one)))
        .filter_map(|(channel, one)| {
            let against = one.against.as_ref()?;
            Some((
                one.at,
                json!({
                    "channel": titles.get(channel).unwrap_or(channel),
                    "video": one.video,
                    "project": one.project,
                    "name": one.name,
                    "lane": one.lane,
                    "text": one.text,
                    "said": one.said,
                    "at": one.at,
                    "against": against,
                }),
            ))
        })
        .collect();
    waiting.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let waiting: Vec<Value> = waiting.into_iter().map(|(_, one)| one).collect();
    Ok(Json(json!({ "waiting": waiting })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(project: &str, name: &str, text: &str, said: &str) -> Asked {
        Asked {
            project: project.to_owned(),
            video: format!("Video {project}"),
            lane: "edit".to_owned(),
            name: name.to_owned(),
            text: text.to_owned(),
            said: said.to_owned(),
            channel_only: false,
            at: 1_796_651_207_357,
            against: None,
        }
    }

    fn drafted(name: &str, text: &str, said: &str) -> DraftLesson {
        DraftLesson {
            name: name.to_owned(),
            lane: "edit".to_owned(),
            text: text.to_owned(),
            said: said.to_owned(),
            ..DraftLesson::default()
        }
    }

    fn before() -> Vec<Asked> {
        vec![
            asked(
                "p1",
                "windows-screens-glide",
                "Windows screens glide slowly between windows, two or three seconds a move.",
                "the windows screens move around a little too fast",
            ),
            asked(
                "p2",
                "risers-before-cut-ins",
                "A riser plays into every cut-in.",
                "we also want to have risers prior to our cut-ins",
            ),
            asked(
                "p2",
                "riser-again",
                "A riser leads into the cut-in.",
                "riser before this cut-in too",
            ),
            asked(
                "p3",
                "date-over-map",
                "The date sits on top of the map.",
                "having the date on top of the map",
            ),
            asked(
                "p4",
                "cut-ins-open-on-a-riser",
                "Every cut-in opens on a riser.",
                "start out the cut-ins with a riser",
            ),
        ]
    }

    #[test]
    fn the_same_ask_in_other_words_is_found_once_a_video() {
        let before = before();
        let others: Vec<&Asked> = before.iter().collect();
        let lesson = drafted(
            "riser-into-cut-ins",
            "Put a riser before each cut-in.",
            "some kind of sound prior to all of our cut-ins, possibly a riser",
        );
        let mut videos: Vec<&str> = alike(&lesson, &others)
            .iter()
            .map(|one| one.project.as_str())
            .collect();
        videos.sort_unstable();
        assert_eq!(videos, ["p2", "p4"]);
        let said = said_of(&[lesson], &others, &[]);
        assert!(said.contains("\"Video p4\" (2026-12-"), "{said}");
        assert!(!said.contains("map") && !said.contains("glide"), "{said}");
    }

    #[test]
    fn an_ask_like_no_other_adds_nothing() {
        let before = before();
        let others: Vec<&Asked> = before.iter().collect();
        let lesson = drafted(
            "outro-charges",
            "The outro names the sentence.",
            "say how long they got at the end",
        );
        assert_eq!(said_of(std::slice::from_ref(&lesson), &others, &[]), "");
        assert_eq!(said_of(&[lesson], &[], &[]), "");
    }

    #[test]
    fn another_lanes_ask_is_not_this_ones() {
        let mut before = before();
        for one in &mut before {
            one.lane = "script".to_owned();
        }
        let others: Vec<&Asked> = before.iter().collect();
        let lesson = drafted("date-on-map", "The date is on the map.", "date on the map");
        assert!(alike(&lesson, &others).is_empty());
    }

    #[test]
    fn a_repeat_is_kept_for_the_words_said_on_each_video() {
        let before = before();
        let others: Vec<&Asked> = before.iter().collect();
        let lesson = drafted(
            "riser-into-cut-ins",
            "Put a riser before each cut-in.",
            "a riser prior to our cut-ins",
        );
        let on = |videos: &[&str]| {
            let videos: Vec<String> = videos.iter().map(|one| (*one).to_owned()).collect();
            repeated(&lesson, &others, &videos)
        };
        let reason = on(&["p2", "p4", "p4"]).unwrap();
        assert!(reason.starts_with("Asked for on 3 videos: "), "{reason}");
        assert!(
            reason.contains("we also want to have risers") && reason.contains("start out"),
            "{reason}"
        );
        // A video that never asked for it, and none at all, are no repeat.
        assert!(on(&["p3"]).is_err());
        assert!(on(&["p9"]).is_err());
        assert!(on(&[]).is_err());
    }

    #[test]
    fn what_the_team_put_away_is_said() {
        let lesson = drafted(
            "riser-into-cut-ins",
            "Put a riser before each cut-in.",
            "a riser here",
        );
        let away = |lane: &str, name: &str, text: &str| Away {
            lane: lane.to_owned(),
            name: name.to_owned(),
            text: text.to_owned(),
        };
        let riser = "A riser before every cut-in.";
        let all = [
            away("edit", "riser-before-cut-ins", riser),
            away("script", "script-riser-cut-ins", riser),
            away("edit", "outro-music", "Sad pads in the outro."),
        ];
        let said = said_of(std::slice::from_ref(&lesson), &[], &all);
        assert!(said.contains("PUT AWAY") && said.contains("riser-before-cut-ins"));
        assert!(!said.contains("outro-music"), "{said}");
        // Each kind of work's drafts are held against its own.
        assert!(!said.contains("script-riser-cut-ins"), "{said}");
        let script = DraftLesson {
            lane: "script".to_owned(),
            ..lesson
        };
        let said = said_of(&[script], &[], &all);
        assert!(said.contains("like script-riser-cut-ins"), "{said}");
        assert!(!said.contains("like riser-before-cut-ins"), "{said}");
    }
}
