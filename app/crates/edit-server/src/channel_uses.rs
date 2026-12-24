//! How this channel's other edits use a sound or a graphic (channel_uses.ts, #111): to answer "is this the riser we've
//! used before?" without copying each published project's JSON by hand.
//!
//! `channel_uses` reads the channel's other edits, newest first (this computer's copy, else the cloud's body read
//! only: never opened, locked or saved here) and answers each use of what's asked for: where it plays, for how long,
//! from where in the sound, how loud, at what speed, and where it sits against the nearest picture cut; a graphic with
//! its render's key. With no words, the sounds the channel's edits use most. `bring` puts one of those sounds among
//! this project's media (the same file in the cloud), or copies an effect's folder whose files are on this computer.
//! `library` kind sound finds them too.

use std::collections::HashMap;
use std::sync::Arc;

use edit_core::{ClipContent, LibraryKind, Media, MediaKind, Project, TrackKind};
use serde_json::Value;

use crate::effect_tools::{text, Answer, Call};
use crate::App;

/// Edits read for one answer: the channel's newest.
const READ_MOST: usize = 15;
/// Uses shown of each sound or graphic; sounds listed with no words.
const USES_SHOWN: usize = 12;
const SOUNDS_LISTED: usize = 30;

/// One of the channel's other edits.
pub struct Edit {
    pub id: String,
    pub name: String,
    pub project: Arc<Project>,
}

/// The channel's other edits, newest first, and how many more there were or couldn't be read.
pub struct Edits {
    pub edits: Vec<Edit>,
    pub unread: usize,
}

/// The channel's projects the cloud lists (not dev ones): id, name, when it changed. None when cloud sync is off.
pub async fn channel_projects(app: &App, channel: &str) -> Option<Vec<(String, String, u64)>> {
    if !app.cloud_projects.on() {
        return None;
    }
    let listed = crate::cloud_projects::remote_list(app).await.ok()?;
    Some(
        listed
            .iter()
            .filter_map(|item| {
                let id = item.get("projectId")?.as_str()?;
                let name = item.get("name")?.as_str()?;
                let summary = item.get("summary");
                let theirs = summary
                    .and_then(|one| one.get("channel"))
                    .and_then(Value::as_str);
                let dev = summary.and_then(|one| one.get("dev")) == Some(&Value::Bool(true));
                (theirs == Some(channel) && !dev).then(|| {
                    (
                        id.to_owned(),
                        name.to_owned(),
                        item.get("updatedAt").and_then(Value::as_u64).unwrap_or(0),
                    )
                })
            })
            .collect(),
    )
}

/// The channel's other edits, newest first (the newest `READ_MOST`).
pub async fn channel_edits(app: &Arc<App>, project: &str) -> Result<Edits, String> {
    let channel = app
        .store
        .get(project)
        .and_then(|live| live.project.channel.clone())
        .filter(|channel| !channel.is_empty())
        .ok_or("This project isn't a channel's: channel_uses reads a channel's other edits.")?;
    let mut found: HashMap<String, (String, u64)> = HashMap::new();
    for one in app.store.visible() {
        if one.channel.as_deref() == Some(channel.as_str())
            && one.id != project
            && !one.dev
            && one.problem.is_none()
        {
            found.insert(one.id.clone(), (one.name.clone(), one.modified_ms));
        }
    }
    for (id, name, updated) in channel_projects(app, &channel).await.unwrap_or_default() {
        if id != project && !found.contains_key(&id) {
            found.insert(id, (name, updated));
        }
    }
    let mut newest: Vec<(String, (String, u64))> = found.into_iter().collect();
    newest.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| a.0.cmp(&b.0)));
    let mut unread = newest.len().saturating_sub(READ_MOST);
    let mut edits = Vec::new();
    for (id, (name, _)) in newest.into_iter().take(READ_MOST) {
        if let Some(here) = app.store.get(&id) {
            edits.push(Edit {
                id,
                name,
                project: here.project,
            });
            continue;
        }
        match crate::cloud_projects::cloud_body(app, &id).await {
            Ok(Some(body)) => edits.push(Edit {
                id,
                name,
                project: body.project,
            }),
            _ => unread += 1,
        }
    }
    Ok(Edits { edits, unread })
}

/// Where the picture cuts: each footage clip's ends on a shown track (not a graphic's, a text's or the subtitles').
pub fn cuts_of(project: &Project) -> Vec<i64> {
    let shown: Vec<&str> = project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video && !track.hidden && !track.subtitles)
        .map(|track| track.id.as_str())
        .collect();
    let footage: Vec<&str> = project
        .media
        .iter()
        .filter(|media| {
            matches!(media.kind, MediaKind::Video | MediaKind::Image) && media.effect.is_none()
        })
        .map(|media| media.id.as_str())
        .collect();
    let mut frames: Vec<i64> = Vec::new();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        if !shown.contains(&clip.track.as_str()) || !footage.contains(&media.as_str()) {
            continue;
        }
        frames.push(clip.start);
        frames.push(clip.end());
    }
    frames.retain(|frame| *frame != 0);
    frames.sort_unstable();
    frames.dedup();
    frames
}

/// One clip of a sound or a graphic in an edit, timed in seconds.
pub struct Use<'a> {
    pub edit: &'a Edit,
    pub clip: &'a edit_core::Clip,
    pub at: f64,
    pub length: f64,
    pub source_in: f64,
    pub gain_db: Option<f64>,
    pub speed: f64,
    /// The picture cut nearest either end, and where the clip starts and ends against it (seconds, + after).
    pub cut: Option<(f64, f64, f64)>,
}

/// Every clip in `edit` of a media `wanted` takes, timed, with its media.
pub fn uses_in<'a>(edit: &'a Edit, wanted: impl Fn(&Media) -> bool) -> Vec<(&'a Media, Use<'a>)> {
    let project = &edit.project;
    let fps = if project.fps() > 0.0 {
        project.fps()
    } else {
        30.0
    };
    let media: HashMap<&str, &Media> = project
        .media
        .iter()
        .filter(|one| wanted(one))
        .map(|one| (one.id.as_str(), one))
        .collect();
    if media.is_empty() {
        return Vec::new();
    }
    let cuts = cuts_of(project);
    let mut uses = Vec::new();
    for clip in &project.clips {
        let (id, source_in, speed, gain) = match &clip.content {
            ClipContent::Audio {
                media,
                source_in,
                speed,
                volume_db,
                ..
            } => (media, *source_in, *speed, Some(f64::from(*volume_db))),
            ClipContent::Video {
                media,
                source_in,
                speed,
                ..
            } => (media, *source_in, *speed, None),
            _ => continue,
        };
        let Some(of) = media.get(id.as_str()) else {
            continue;
        };
        let (start, end) = (clip.start, clip.end());
        let away = |cut: i64| (cut - start).abs().min((cut - end).abs());
        let nearest = cuts.iter().copied().min_by_key(|cut| away(*cut));
        uses.push((
            *of,
            Use {
                edit,
                clip,
                at: start as f64 / fps,
                length: clip.duration as f64 / fps,
                source_in,
                gain_db: gain,
                speed,
                cut: nearest.map(|cut| {
                    (
                        cut as f64 / fps,
                        (start - cut) as f64 / fps,
                        (end - cut) as f64 / fps,
                    )
                }),
            },
        ));
    }
    uses.sort_by(|a, b| a.1.at.total_cmp(&b.1.at));
    uses
}

/// A time as the timeline shows it: 1:02.40.
fn clock(seconds: f64) -> String {
    let minutes = (seconds / 60.0).floor();
    format!("{minutes}:{:05.2}", seconds - minutes * 60.0)
}

fn signed_seconds(seconds: f64) -> String {
    format!(
        "{}{:.2} s",
        if seconds >= 0.0 { "+" } else { "−" },
        seconds.abs()
    )
}

fn speed_text(speed: f64) -> String {
    let shown = format!("{speed}");
    shown.strip_suffix(".0").map(str::to_owned).unwrap_or(shown)
}

/// One use, a line: where, how long, from where, how loud, how fast, and against the cut.
fn use_line(one: &Use) -> String {
    let mut parts = vec![
        format!("{} for {:.2} s", clock(one.at), one.length),
        format!("source_in {:.2}", one.source_in),
    ];
    if let Some(gain) = one.gain_db {
        parts.push(format!(
            "{}{gain:.1} dB",
            if gain >= 0.0 { "+" } else { "" }
        ));
    }
    if (one.speed - 1.0).abs() > f64::EPSILON {
        parts.push(if one.speed < 0.0 {
            format!("REVERSED at {}×", speed_text(one.speed.abs()))
        } else {
            format!("speed {}×", speed_text(one.speed))
        });
    }
    let cut = match one.cut {
        None => "no cut near".to_owned(),
        Some((at, start, end)) => format!(
            "cut at {}: starts {}, ends {}",
            clock(at),
            signed_seconds(start),
            signed_seconds(end)
        ),
    };
    format!(
        "  - {}: {}; {cut} (clip {})",
        one.edit.name,
        parts.join(", "),
        one.clip.id
    )
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        values.get(middle).copied()
    } else {
        Some((values.get(middle.checked_sub(1)?)? + values.get(middle)?) / 2.0)
    }
}

/// A sound's (or graphic's) uses, as one heading and its uses, most used first.
fn grouped<'a>(
    uses: Vec<(&'a Media, Use<'a>)>,
    key: impl Fn(&Media) -> String,
    title: impl Fn(&[(&'a Media, Use<'a>)]) -> String,
) -> Vec<String> {
    let mut by: Vec<(String, Vec<(&Media, Use)>)> = Vec::new();
    for one in uses {
        let named = key(one.0);
        match by.iter_mut().find(|(there, _)| *there == named) {
            Some((_, all)) => all.push(one),
            None => by.push((named, vec![one])),
        }
    }
    by.sort_by_key(|one| std::cmp::Reverse(one.1.len()));
    by.into_iter()
        .map(|(_, all)| {
            let mut edits: Vec<&str> = all.iter().map(|(_, one)| one.edit.id.as_str()).collect();
            edits.sort_unstable();
            edits.dedup();
            let gains = median(all.iter().filter_map(|(_, one)| one.gain_db).collect());
            let ends = median(
                all.iter()
                    .filter_map(|(_, one)| one.cut.map(|cut| cut.2))
                    .collect(),
            );
            let mut facts = vec![format!(
                "{} use{} in {} edit{}",
                all.len(),
                if all.len() == 1 { "" } else { "s" },
                edits.len(),
                if edits.len() == 1 { "" } else { "s" }
            )];
            if let Some(gain) = gains {
                facts.push(format!(
                    "usually {}{gain:.1} dB",
                    if gain >= 0.0 { "+" } else { "" }
                ));
            }
            if let Some(end) = ends {
                facts.push(format!("usually ends {} from the cut", signed_seconds(end)));
            }
            let mut shown: Vec<String> = all
                .iter()
                .take(USES_SHOWN)
                .map(|(_, one)| use_line(one))
                .collect();
            if all.len() > USES_SHOWN {
                shown.push(format!("  … {} more", all.len() - USES_SHOWN));
            }
            format!(
                "- {}: {}\n{}",
                title(&all),
                facts.join(", "),
                shown.join("\n")
            )
        })
        .collect()
}

/// The most of an answer that's uses, in characters: every graphic of 15 edits took 131,804, more than Claude is shown at
/// once and read again with each of its later steps. The rest are named, to be asked for.
const LISTED_MOST: usize = 14_000;

/// `lines` whole, the most used first, while they fit; then only the names of the rest.
fn listed(lines: &[String]) -> String {
    let mut size = 0;
    let whole = lines
        .iter()
        .take_while(|line| {
            size += line.len() + 1;
            size <= LISTED_MOST
        })
        .count()
        .max(1);
    let (shown, rest) = lines.split_at(whole.min(lines.len()));
    let mut said = shown.join("\n");
    if rest.is_empty() {
        return said;
    }
    let mut names: Vec<&str> = Vec::new();
    let mut size = 0;
    for line in rest {
        let first = line.lines().next().unwrap_or_default();
        let name = first.trim_start_matches("- ");
        let name = name.split(" (").next().unwrap_or(name);
        let name = name.split(": ").next().unwrap_or(name);
        size += name.len() + 2;
        if size > LISTED_MOST / 4 {
            break;
        }
        names.push(name);
    }
    let unnamed = rest.len() - names.len();
    said.push_str(&format!(
        "\nUsed less, by name (query with one's words shows its uses): {}{}",
        names.join(", "),
        if unnamed > 0 {
            format!(", and {unnamed} more")
        } else {
            String::new()
        }
    ));
    said
}

fn has_words(name: &str, words: &[String]) -> bool {
    let lower = name.to_lowercase();
    words.iter().all(|word| lower.contains(word.as_str()))
}

/// A copy of another edit's sound among this project's media: the same file in the cloud. Its media id.
fn bring(app: &App, project: &str, edit: &Edit, media: &Media) -> Result<String, String> {
    let original = media
        .cloud
        .as_ref()
        .map(|cloud| cloud.original.clone())
        .filter(|original| !original.is_empty())
        .ok_or_else(|| {
            format!(
                "{} is only on the computer that made {}: import it there, or pick it from list_library",
                media.name, edit.name
            )
        })?;
    let port = app.port();
    let (_, id) = app.store.update(project, "agent", |edited| {
        if let Some(same) = edited.media.iter().find(|one| {
            one.cloud
                .as_ref()
                .is_some_and(|cloud| cloud.original == original)
        }) {
            return Ok(same.id.clone());
        }
        let id = edited.fresh_id("m");
        let key = media
            .cloud
            .as_ref()
            .and_then(|cloud| cloud.proxy.clone())
            .unwrap_or_else(|| original.clone());
        let mut copy = media.clone();
        copy.id.clone_from(&id);
        copy.path = crate::cloud_media::playback_path(&key, port);
        edited.media.push(copy);
        Ok(id)
    })?;
    Ok(id)
}

/// An effect of the channel's edits by exact name, newest edit first, when its folder is on this computer.
fn effect_named<'a>(app: &App, edits: &'a [Edit], name: &str) -> Option<(&'a Edit, String)> {
    for edit in edits {
        if app.store.get(&edit.id).is_none() {
            continue;
        }
        let Some(effect) = edit
            .project
            .media
            .iter()
            .filter_map(|one| one.effect.as_deref())
            .find(|effect| effect.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        if crate::effects::folder(&app.store, &edit.id, effect).is_ok_and(|dir| dir.is_dir()) {
            return Some((edit, effect.to_owned()));
        }
    }
    None
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if !target.exists() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Copies an effect's folder from another edit of the channel into this one and puts it among its media.
async fn bring_effect(
    app: &Arc<App>,
    project: &str,
    edit: &Edit,
    effect: &str,
) -> Result<String, String> {
    let here = crate::effects::folder(&app.store, project, effect)?;
    if let Some(there) = app.store.get(project).and_then(|live| {
        live.project
            .media
            .iter()
            .find(|one| one.effect.as_deref() == Some(effect))
            .map(|one| one.id.clone())
    }) {
        return Ok(format!(
            "{effect} is already here as media {there}: place it with apply_edit_plan."
        ));
    }
    if !here.exists() {
        let source = crate::effects::folder(&app.store, &edit.id, effect)?;
        let target = here.clone();
        tokio::task::spawn_blocking(move || copy_dir(&source, &target))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
    }
    let (media, duration) = crate::effects::look::add(app, project, effect).await?;
    Ok(format!(
        "{effect} copied from {} and added here as media {media} ({duration:.2} s): place it with apply_edit_plan, then change its case words and settings to this video's.",
        edit.name
    ))
}

pub async fn channel_uses(call: Call) -> Answer {
    let (app, project, args) = (&call.app, call.project.as_str(), &call.args);
    let effect = args.get("kind").and_then(Value::as_str) == Some("effect");
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let words: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let Edits { edits, unread } = channel_edits(app, project).await?;
    let read = format!(
        "{} of this channel's other edits read, newest first{}",
        edits.len(),
        if unread > 0 {
            format!(" ({unread} more not read)")
        } else {
            String::new()
        }
    );
    if let Some(wanted) = args
        .get("bring")
        .and_then(Value::as_str)
        .filter(|one| !one.is_empty())
    {
        if effect {
            let (edit, name) = effect_named(app, &edits, wanted).ok_or_else(|| {
                format!("no effect \"{wanted}\" with its files on this computer in {read}: channel_uses with kind effect and words lists them by name")
            })?;
            return Ok(text(bring_effect(app, project, edit, &name).await?));
        }
        let found = edits.iter().find_map(|edit| {
            edit.project
                .media
                .iter()
                .find(|one| {
                    one.kind == MediaKind::Audio && one.name.to_lowercase() == wanted.to_lowercase()
                })
                .map(|media| (edit, media))
        });
        let (edit, media) = found.ok_or_else(|| {
            format!("no sound \"{wanted}\" in {read}: channel_uses with words lists them by name")
        })?;
        let id = bring(app, project, edit, media)?;
        return Ok(text(format!(
            "{} is media {id} here (the same file as in {}): place it with apply_edit_plan as the team did, at the source_in, gain and timing against the cut its uses show.",
            media.name, edit.name
        )));
    }
    if edits.is_empty() {
        return Ok(text(format!(
            "No other edits of this channel to read{}.",
            if unread > 0 {
                format!(" ({unread} couldn't be read now)")
            } else {
                String::new()
            }
        )));
    }
    let named_like = if words.is_empty() {
        String::new()
    } else {
        format!(" named like \"{query}\"")
    };
    if effect {
        let uses: Vec<_> = edits
            .iter()
            .flat_map(|edit| {
                uses_in(edit, |media| {
                    media
                        .effect
                        .as_deref()
                        .is_some_and(|name| has_words(name, &words))
                })
            })
            .collect();
        if uses.is_empty() {
            return Ok(text(format!("No graphic{named_like} in {read}.")));
        }
        let lines = grouped(
            uses,
            |media| media.effect.clone().unwrap_or_default(),
            |all| {
                let renders: Vec<String> = all
                    .iter()
                    .filter_map(|(media, one)| {
                        media
                            .cloud
                            .as_ref()
                            .map(|cloud| format!("{}: {}", one.edit.name, cloud.original))
                    })
                    .take(3)
                    .collect();
                format!(
                    "{}{}",
                    all.first()
                        .and_then(|(media, _)| media.effect.clone())
                        .unwrap_or_default(),
                    if renders.is_empty() {
                        String::new()
                    } else {
                        format!(" (renders: {})", renders.join("; "))
                    }
                )
            },
        );
        return Ok(text(format!("Graphics in {read}:\n{}", listed(&lines))));
    }
    let uses: Vec<_> = edits
        .iter()
        .flat_map(|edit| {
            uses_in(edit, |media| {
                media.kind == MediaKind::Audio
                    && if words.is_empty() {
                        media.is_sound_effect() && media.library != Some(LibraryKind::Music)
                    } else {
                        has_words(&media.name, &words)
                    }
            })
        })
        .collect();
    if uses.is_empty() {
        return Ok(text(format!(
            "No sound{named_like} in {read}. list_library has the team's sound library."
        )));
    }
    let lines = grouped(
        uses,
        |media| media.name.to_lowercase(),
        |all| {
            all.first().map_or_else(String::new, |(media, _)| {
                format!(
                    "{} ({:.2} s long{})",
                    media.name,
                    media.duration,
                    if media.library == Some(LibraryKind::Sfx) {
                        ", from the team's sound library"
                    } else {
                        ""
                    }
                )
            })
        },
    );
    let lines: Vec<String> = if words.is_empty() {
        lines.into_iter().take(SOUNDS_LISTED).collect()
    } else {
        lines
    };
    Ok(text(format!(
        "Sounds in {read}{}:\n{}\nbring: a sound's name puts it among this project's media.",
        if words.is_empty() {
            ", most used first"
        } else {
            ""
        },
        listed(&lines)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_names_what_it_has_no_room_for() {
        let few = ["- a (renders: x): 2 uses\n  0:01.00".to_owned()];
        assert_eq!(listed(&few), few[0]);
        let many: Vec<String> = (0..600)
            .map(|n| format!("- card-{n} (renders: r{n}): 1 use\n{}", "x".repeat(500)))
            .collect();
        let said = listed(&many);
        assert!(said.len() < 20_000, "{}", said.len());
        assert!(said.starts_with("- card-0 (renders: r0): 1 use\n"));
        assert!(
            said.contains("shows its uses): card-26, card-27,"),
            "{said}"
        );
        assert!(!said.contains("renders: r26"));
        assert!(said.ends_with(" more"));
    }

    #[test]
    fn times_read_as_the_timeline_shows_them() {
        assert_eq!(clock(62.4), "1:02.40");
        assert_eq!(clock(5.0), "0:05.00");
        assert_eq!(signed_seconds(-0.25), "−0.25 s");
        assert_eq!(signed_seconds(0.5), "+0.50 s");
        assert_eq!(speed_text(2.0), "2");
        assert_eq!(speed_text(1.5), "1.5");
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![1.0, 2.0]), Some(1.5));
        assert_eq!(median(Vec::new()), None);
    }
}
