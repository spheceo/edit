//! The team's earlier videos an edit plays, in another language (languages.ts `earlierVideos`): a clip of a finished
//! video of ours (a recap, "last time on…") plays that video exported in the language, not its English.
//!
//! A media file is one of ours when its title is a project's name (`title_key`: yt-dlp's look-alike characters, curly
//! quotes, case and spacing don't count), or, retitled on YouTube since, when it's on one of the team's channels and
//! exactly one project's edit is as long as it. That project must still be the same cut (within 2 s). It's put in the
//! language itself first (its own earlier videos too), only as far as it's played (`played_to`), then exported that
//! far into `<media>/<project>/languages/<title> (<code>, <end>, <hash of its edit in the language>).mp4`, added to
//! the edit's media, and named by each clip's entry. A changed or missing excerpt is rendered again. Once its
//! replacement is in the language map, unreferenced older versions can leave both media and the disk.
//! Footage cleared from the cloud is brought back once (archive.rs) and the export tried again. A failed part fails
//! the language so an export or a share can't present the English fallback as a finished translation.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use edit_core::{Clip, ClipContent, InLanguage, Media, MediaKind, Project};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::effects::ready;
use crate::exports::{self, Extra};
use crate::in_language::{in_language, language_name};
use crate::{diag, languages, App};
pub(crate) mod retention;

/// How long an earlier video's export in a language may take (two hours of edit took 25 minutes here).
const EXPORT_MOST: Duration = Duration::from_secs(3 * 60 * 60);
const LOOK: Duration = Duration::from_secs(2);
/// How far a file's length may be off its project's edit: an encoder's padding, not another cut.
const SAME_CUT: f64 = 2.0;

static EXTENSION: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\.[A-Za-z0-9]{2,4}$").ok());
static VIDEO_ID: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\s*\[([A-Za-z0-9_-]{11})\]$").ok());

fn bare(file: &str) -> &str {
    let at = EXTENSION.as_ref().and_then(|end| end.find(file));
    at.and_then(|end| file.get(..end.start())).unwrap_or(file)
}

/// The title a video file carries: its name less its extension, and a YouTube download's ` [<id>]`.
pub fn title_of(file: &str) -> String {
    let name = bare(file);
    let id = VIDEO_ID.as_ref().and_then(|id| id.find(name));
    let title = id.and_then(|id| name.get(..id.start())).unwrap_or(name);
    title.trim().to_owned()
}

/// The YouTube id a download's file name carries (`<title> [<id>].mp4`).
pub fn download_id(file: &str) -> Option<String> {
    let found = VIDEO_ID.as_ref()?.captures(bare(file))?;
    Some(found.get(1)?.as_str().to_owned())
}

/// A title as compared with a project's name: yt-dlp writes a file's `* ? : " < > |` as their full-width look-alikes
/// and `/ \` as `⧸ ⧹`; curly quotes are straight ones, and case and spacing don't count.
pub fn title_key(title: &str) -> String {
    let mut plain = String::new();
    for letter in title.chars() {
        match letter {
            '\u{ff01}'..='\u{ff5e}' => {
                plain.extend(char::from_u32(u32::from(letter) - 0xfee0));
            }
            '⧸' => plain.push('/'),
            '⧹' => plain.push('\\'),
            '“' | '”' => plain.push('"'),
            '‘' | '’' => plain.push('\''),
            '…' => plain.push_str("..."),
            _ => plain.push(letter),
        }
    }
    let words: Vec<&str> = plain.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

/// Of projects' edits (id → seconds), the one as long as a file of `seconds`; none, or two alike, is nobody.
pub fn only_as_long(lengths: &BTreeMap<String, f64>, seconds: f64) -> Option<String> {
    let mut same = lengths
        .iter()
        .filter(|(_, length)| (**length - seconds).abs() <= SAME_CUT);
    match (same.next(), same.next()) {
        (Some((id, _)), None) => Some(id.clone()),
        _ => None,
    }
}

/// The frame (at `rate`) of an earlier video as far as `clips` play it, a second over; only what's before `until` (a
/// frame of their edit, at `fps`) is played.
pub fn played_to(clips: &[&Clip], fps: f64, rate: f64, until: Option<i64>) -> i64 {
    let mut seconds = 0.0f64;
    for clip in clips {
        let ClipContent::Video {
            source_in, speed, ..
        } = &clip.content
        else {
            continue;
        };
        let frames = until.map_or(clip.duration, |until| clip.duration.min(until - clip.start));
        if frames > 0 {
            seconds = seconds.max(source_in + frames as f64 / fps * speed);
        }
    }
    (seconds * rate).ceil() as i64 + rate.round() as i64
}

/// What names an earlier video's export in `code`: its edit in the language, less what the store works out for itself
/// on every save (a clip's `room`, measured from its footage's words).
pub fn made_of(project: &Project, code: &str) -> String {
    let mut clips = json!(in_language(project, code).clips);
    for clip in clips.as_array_mut().into_iter().flatten() {
        if let Some(clip) = clip.as_object_mut() {
            clip.remove("room");
        }
    }
    let hash = Sha256::digest(clips.to_string().as_bytes());
    crate::tunnel::hex(&hash).chars().take(10).collect()
}

/// The clips that may play an earlier video of ours, by their media: a whole title for a name, not an effect, and not
/// set by hand in the language. Looked at every time, kept or not: the earlier video's own edit may have changed.
fn candidates<'a>(project: &'a Project, code: &str) -> Vec<(&'a Media, Vec<&'a Clip>)> {
    let language = project.languages.get(code);
    let mut found: Vec<(&Media, Vec<&Clip>)> = Vec::new();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        let Some(media) = project.media(media) else {
            continue;
        };
        let by_hand = language
            .and_then(|language| language.clips.get(&clip.id))
            .is_some_and(|entry| entry.own && entry.from == media.id);
        let titled = title_of(&media.name).contains(char::is_whitespace);
        if media.kind != MediaKind::Video || media.effect.is_some() || by_hand || !titled {
            continue;
        }
        match found.iter_mut().find(|(one, _)| one.id == media.id) {
            Some((_, clips)) => clips.push(clip),
            None => found.push((media, vec![clip])),
        }
    }
    found
}

/// Whether the edit plays nothing that may be an earlier video of ours.
pub fn none_played(project: &Project, code: &str) -> bool {
    candidates(project, code).is_empty()
}

/// Every project here and in the cloud: its id, name, seconds (0 unknown), the one edited last first.
async fn every_project(app: &Arc<App>) -> Vec<(String, String, f64)> {
    let length = |frames: Option<f64>, fps: Option<f64>| match (frames, fps) {
        (Some(frames), Some(fps)) if fps > 0.0 => frames / fps,
        _ => 0.0,
    };
    let worker = Arc::clone(app);
    let here = tokio::task::spawn_blocking(move || worker.store.visible())
        .await
        .unwrap_or_default();
    let mut rows: BTreeMap<String, (u64, String, f64)> = BTreeMap::new();
    for one in here {
        let seconds = length(Some(one.duration_frames as f64), Some(f64::from(one.fps)));
        rows.insert(one.id, (one.modified_ms, one.name, seconds));
    }
    let cloud = crate::cloud_projects::list(app).await;
    for item in cloud
        .get("projects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(id), Some(name)) = (
            item.get("id").and_then(Value::as_str),
            item.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        let at = item
            .get("updated_ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as u64;
        let number = |name: &str| item.get("summary")?.get(name)?.as_f64();
        let seconds = length(number("durationFrames"), number("fps"));
        rows.entry(id.to_owned())
            .and_modify(|row| row.0 = row.0.max(at))
            .or_insert_with(|| (at, name.to_owned(), seconds));
    }
    let mut rows: Vec<_> = rows.into_iter().collect();
    rows.sort_by_key(|(_, (at, _, _))| std::cmp::Reverse(*at));
    rows.into_iter()
        .map(|(id, (_, name, seconds))| (id, name, seconds))
        .collect()
}

/// Whose channel each downloaded video is on, asked once: a share asks again for each language and each export.
static CHANNEL_OF: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

/// An earlier video retitled on YouTube once it was up: no project has its title, so the one whose edit is as long as
/// the file is it, only when the video is on one of the team's channels (another channel's footage as long as some
/// edit by chance is left alone).
async fn retitled(
    app: &Arc<App>,
    project: &Project,
    media: &Media,
    all: &[(String, String, f64)],
) -> Option<String> {
    let from = media
        .origin
        .as_deref()
        .and_then(|from| from.strip_prefix("youtube:"));
    let video = download_id(&media.name).or_else(|| from.map(str::to_owned))?;
    let lengths: BTreeMap<String, f64> = all
        .iter()
        .filter(|(id, _, seconds)| *seconds > 0.0 && *id != project.id)
        .map(|(id, _, seconds)| (id.clone(), *seconds))
        .collect();
    let found = only_as_long(&lengths, media.duration)?;
    let listed = crate::channels::list(app, true).await.ok()?;
    let ours: Vec<&str> = listed
        .iter()
        .filter_map(|one| one.get("youtubeId").and_then(Value::as_str))
        .collect();
    if ours.is_empty() {
        return None;
    }
    let kept = CHANNEL_OF.lock().get(&video).cloned();
    let channel = match kept {
        Some(channel) => channel,
        None => {
            let args = ["--skip-download", "--no-warnings", "--print", "channel_id"];
            let args = args.map(str::to_owned);
            match crate::ideas::youtube::ask(app, &video, &args, |one| one.code == 0, None).await {
                Ok(asked) => {
                    let channel = asked.stdout.trim().to_owned();
                    CHANNEL_OF.lock().insert(video, channel.clone());
                    channel
                }
                Err(error) => {
                    let title = title_of(&media.name);
                    let why = error.message;
                    diag::warn(
                        "languages",
                        &format!("\"{title}\": whose video it is couldn't be asked: {why}"),
                    );
                    return None;
                }
            }
        }
    };
    if !ours.contains(&channel.as_str()) {
        return None;
    }
    let title = title_of(&media.name);
    diag::info(
        "languages",
        &format!(
            "\"{title}\" is retitled: its project is {found}, as long as it and on our channel"
        ),
    );
    Some(found)
}

type Made = Result<BTreeMap<String, InLanguage>, String>;

/// The team's earlier videos the edit plays, in the language, as entries by clip id. `until`: the frame of the edit
/// past which nothing is played. Boxed: an earlier video may play one of its own.
pub(crate) fn made<'a>(
    app: &'a Arc<App>,
    id: &'a str,
    code: &'a str,
    cards: &'a mut languages::CardTranslations,
    until: Option<i64>,
) -> Pin<Box<dyn Future<Output = Made> + Send + 'a>> {
    Box::pin(async move {
        let project = app.store.get(id).ok_or("no such project")?.project;
        let played = candidates(&project, code);
        let mut entries = BTreeMap::new();
        if played.is_empty() {
            return Ok(entries);
        }
        let all = every_project(app).await;
        for (media, mut clips) in played {
            clips.retain(|clip| until.is_none_or(|end| clip.start < end));
            if clips.is_empty() {
                continue;
            }
            let title = title_of(&media.name);
            let key = title_key(&title);
            let mut ids: Vec<String> = all
                .iter()
                .filter(|(one, name, _)| *one != project.id && title_key(name) == key)
                .map(|(one, _, _)| one.clone())
                .collect();
            if ids.is_empty() {
                ids.extend(retitled(app, &project, media, &all).await);
            }
            if ids.is_empty() {
                continue;
            }
            let kept = project.languages.get(code).map(|language| &language.clips);
            let made = earlier_in(app, &project, &ids, media, (&clips, until), code, cards)
                .await
                .map_err(|why| format!("the \"{title}\" part: {why}"))?;
            for clip in clips {
                let had = kept.and_then(|kept| kept.get(&clip.id));
                if had.and_then(|had| had.media.as_ref()) == Some(&made) {
                    continue;
                }
                let entry = InLanguage {
                    from: media.id.clone(),
                    media: Some(made.clone()),
                    ..InLanguage::default()
                };
                entries.insert(clip.id.clone(), entry);
            }
        }
        Ok(entries)
    })
}

/// The first of projects `ids` whose edit is `media`'s cut.
async fn same_cut(app: &Arc<App>, ids: &[String], media: &Media) -> Result<String, String> {
    let mut seen = "its project isn't here or in the cloud".to_owned();
    for id in ids {
        if let Err(why) = crate::cloud_projects::fetch_here(app, id).await {
            let why = why.message;
            diag::warn("languages", &format!("{id}: bringing it here: {why}"));
        }
        let Some(live) = app.store.get(id) else {
            continue;
        };
        let length = live.project.duration() as f64 / live.project.fps();
        if (length - media.duration).abs() <= SAME_CUT {
            return Ok(id.clone());
        }
        seen = format!(
            "its file is {:.2} s and its project's edit {length:.2} s, not the same cut",
            media.duration
        );
    }
    Err(seen)
}

/// The first of projects `ids` whose edit is `media`'s cut, made in `code` and exported from its start to as far as
/// the selected clips play it: the export's media in `project`.
async fn earlier_in(
    app: &Arc<App>,
    project: &Project,
    ids: &[String],
    media: &Media,
    (clips, until): (&[&Clip], Option<i64>),
    code: &str,
    cards: &mut languages::CardTranslations,
) -> Result<String, String> {
    let other = same_cut(app, ids, media).await?;
    let theirs = || {
        let live = app.store.get(&other).ok_or("its project is gone")?;
        Ok::<_, String>(live.project)
    };
    let own = theirs()?;
    let end = played_to(clips, project.fps(), own.fps(), until).min(own.duration());
    languages::translate_until(app, &other, code, Some(end), cards).await?;
    let own = theirs()?;
    let title: String = title_of(&media.name)
        .chars()
        .map(|c| {
            if "/\\:*?\"<>|".contains(c) || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .take(100)
        .collect();
    let file = format!(
        "{} ({code}, {end}, {}).mp4",
        title.trim(),
        made_of(&own, code)
    );
    let folder = app.store.uploads_dir(&project.id).join("languages");
    let output = folder.join(&file);
    let _pin = crate::file_pins::pin([&output]);
    let named = app.store.get(&project.id).and_then(|live| {
        live.project
            .media
            .iter()
            .find(|media| media.name == file && retention::render_path(&folder, media).is_some())
            .cloned()
    });
    if let Some(had) = &named {
        if available(app, had).await? {
            return Ok(had.id.clone());
        }
    }
    if !has_bytes(&output, None) {
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        let mut done = export(app, &other, code, end, &output).await;
        let gone =
            |why: &String| why.contains("didn't come in") || why.contains("isn't in the cloud");
        if done.as_ref().is_err_and(gone) {
            let name = language_name(code);
            diag::info(
                "languages",
                &format!(
                    "{}: its footage isn't in the cloud: bringing it back for its {name} export",
                    own.name
                ),
            );
            if let Err(why) = brought_back(app, &other).await {
                diag::warn(
                    "languages",
                    &format!("{}: bringing its footage back: {why}", own.name),
                );
            }
            done = export(app, &other, code, end, &output).await;
        }
        done.map_err(|why| format!("export failed: {why}"))?;
    }
    let (worker, id) = (Arc::clone(app), project.id.clone());
    let path = output.to_string_lossy().into_owned();
    let added = tokio::task::spawn_blocking(move || {
        crate::import::import_earlier(
            &worker,
            &id,
            path,
            named.as_ref().map(|had| had.id.as_str()),
        )
    })
    .await
    .map_err(|error| error.to_string())??;
    let failed = || {
        format!(
            "its export couldn't be added to the edit: {}",
            added.errors.join("; ")
        )
    };
    added.added.first().cloned().ok_or_else(failed)
}

fn has_bytes(path: &std::path::Path, size: Option<u64>) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| {
        meta.is_file() && meta.len() > 0 && size.is_none_or(|size| meta.len() == size)
    })
}

/// A cloud-backed excerpt can play from its local original or fetch it in
/// the usual export path. An R2 outage is distinct from a confirmed miss.
async fn available(app: &App, media: &Media) -> Result<bool, String> {
    let Some(cloud) = &media.cloud else {
        return Ok(has_bytes(std::path::Path::new(&media.path), None));
    };
    let size = (cloud.size > 0).then_some(cloud.size);
    let original = crate::cloud_media::local_path(&app.store.cache_dir(), &cloud.original);
    if has_bytes(&original, size) {
        return Ok(true);
    }
    if !app.cloud.enabled() {
        return Ok(false);
    }
    app.cloud
        .head(&cloud.original)
        .await
        .map(|head| {
            head.is_some_and(|head| head.size > 0 && size.is_none_or(|size| head.size == size))
        })
        .map_err(|error| error.message().to_owned())
}

/// Waits for project `id`'s export to end, one at a time a project.
async fn export_over(app: &App, id: &str) -> Result<(), String> {
    let began = Instant::now();
    while app.exports.running_for(id).is_some() {
        if began.elapsed() > EXPORT_MOST {
            return Err("an export of it took over three hours".to_owned());
        }
        tokio::time::sleep(LOOK).await;
    }
    Ok(())
}

/// Project `id` in `code`, its first `end` frames, exported to `output`. Written under another name until it's whole.
async fn export(
    app: &Arc<App>,
    id: &str,
    code: &str,
    end: i64,
    output: &std::path::Path,
) -> Result<(), String> {
    ready::renders(app, id, None, ready::MOST, None).await?;
    let mut options = exports::options_of(None)?;
    options.range = Some([0, end]);
    options.chapters = Vec::new();
    let part: PathBuf = output.with_extension("part.mp4");
    let began = Instant::now();
    let started = loop {
        // Another language's export of it (Spanish and German made side by side) is waited for, not refused.
        export_over(app, id).await?;
        let project = app.store.get(id).ok_or("its project is gone")?.project;
        let (worker, options, part) = (Arc::clone(app), options.clone(), part.clone());
        let extra = Extra {
            keep_local: true,
            stretch: true,
            language: Some(code.to_owned()),
            ..Extra::default()
        };
        let started = tokio::task::spawn_blocking(move || {
            exports::start(&worker, (*project).clone(), options, &part, extra, None)
        })
        .await
        .map_err(|error| error.to_string())?;
        match started {
            Err(_) if app.exports.running_for(id).is_some() && began.elapsed() < EXPORT_MOST => {}
            started => break started?,
        }
    };
    export_over(app, id).await?;
    let shown = started.to_string_lossy();
    let ended = app.exports.now(id).filter(|now| now.path == shown);
    match ended {
        Some(now) if now.state != "done" => {
            Err(now.error.unwrap_or_else(|| format!("it was {}", now.state)))
        }
        _ if !started.is_file() => Err("see the log".to_owned()),
        _ => {
            app.exports
                .unlist(app.store.home(), id, &[shown.into_owned()]);
            std::fs::rename(&started, output).map_err(|error| error.to_string())
        }
    }
}

/// An earlier video's cleared footage brought back once, however many languages ask: a second waits for the first's.
async fn brought_back(app: &Arc<App>, id: &str) -> Result<(), String> {
    static TURNS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(Mutex::default);
    let turn = Arc::clone(TURNS.lock().entry(id.to_owned()).or_default());
    if let Ok(_mine) = turn.try_lock() {
        let (leave, links) = (Default::default(), Default::default());
        return crate::archive::bring_back(app, id, &leave, &links).await;
    }
    let _after = turn.lock().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(start: i64, duration: i64, source_in: f64, speed: f64) -> Clip {
        serde_json::from_value(json!({
            "id": "c1", "track": "v1", "start": start, "duration": duration, "type": "video", "media": "m1",
            "source_in": source_in, "speed": speed, "transform": { "x": 0, "y": 0, "scale": 1 },
        }))
        .unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn a_file_says_its_projects_name() {
        assert_eq!(
            title_of("Cops Discover Fellow Officer While On Duty [JVV97KhzkdY].mp4"),
            "Cops Discover Fellow Officer While On Duty"
        );
        assert_eq!(
            title_of("Mom Leaves 5 Kids [a-b_c123456].webm"),
            "Mom Leaves 5 Kids"
        );
        assert_eq!(title_of("Interview [part 2].mov"), "Interview [part 2]");
        assert_eq!(
            download_id("Paid Meetup [IFkPBcLK3RU].mp4").as_deref(),
            Some("IFkPBcLK3RU")
        );
        assert_eq!(download_id("Interview [part 2].mov"), None);
    }

    #[test]
    fn look_alike_characters_quotes_case_and_spacing_dont_count() {
        assert_eq!(
            title_key("Making AI N＊des of Students"),
            title_key("Making AI N*des of Students")
        );
        assert_eq!(
            title_key("Who Did It？ Mom： ＂Not Me＂ ｜ Part 1⧸2"),
            title_key("Who Did It? Mom: \"Not Me\" | Part 1/2")
        );
        assert_eq!(
            title_key("“Grieving” Husband  Has No Idea"),
            title_key("\"grieving\" husband has no idea")
        );
        assert_ne!(
            title_key("Cops Surprise Trooper"),
            title_key("Cops Surprise Troopers")
        );
    }

    #[test]
    fn a_retitled_video_is_the_one_project_as_long_as_it() {
        let mut lengths = BTreeMap::from([
            ("chairman".to_owned(), 5898.5),
            ("grieving".to_owned(), 5864.1),
            ("teacher".to_owned(), 4558.8),
        ]);
        assert_eq!(only_as_long(&lengths, 5898.63).as_deref(), Some("chairman"));
        assert_eq!(only_as_long(&lengths, 4562.4), None);
        lengths.insert("copy".to_owned(), 5899.4);
        assert_eq!(only_as_long(&lengths, 5898.63), None);
    }

    #[test]
    fn its_exported_only_as_far_as_its_played() {
        let (long, short) = (
            clip(49657, 7081 * 30, 0.0, 1.0),
            clip(49416, 240, 96.0, 1.0),
        );
        let both = [&long, &short];
        assert_eq!(played_to(&both, 30.0, 30.0, None), 7081 * 30 + 30);
        assert_eq!(
            played_to(&both, 30.0, 30.0, Some(4332 * 30)),
            4332 * 30 - 49657 + 30
        );
        let fast = clip(100, 60, 10.0, 2.0);
        assert_eq!(played_to(&[&fast], 30.0, 30.0, Some(50)), 30);
        assert_eq!(played_to(&[&fast], 30.0, 30.0, None), 14 * 30 + 30);
    }
}
