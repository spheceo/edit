//! `edit stills`, `edit frames` and `edit clip` (cli_stills.ts, cli_make.ts): the edit as it exports, as files here.
//!
//!   stills <id> <time> [<time> …] [--sweep [--every 5]] [--watermark] [--language es] [--out <dir>]
//!                             frames drawn by the agent's `render_frame` (what the export draws there), a few at once,
//!                             each written as `<short id>-<m>m<ss>s.png` and its path printed in the order asked;
//!                             --sweep adds the middle of every coded graphic's clip and a frame every N minutes, and
//!                             says which timeline graphics are unrendered, hidden or empty
//!   frames <id> <from>-<to> [--every N] | frames <id> --all [--every N]
//!                             every Nth frame of a stretch as PNGs (`POST /api/projects/{id}/frames`, 24 a call)
//!   clip <id> <from>-<to>     the stretch as an MP4: the house export of that range, followed to its end
//!
//! A time is seconds (14, 12.5), m:ss (0:14, 1:02.5), h:mm:ss, or a frame (300f); a stretch ends just before <to>.
//! What's made lands in --out (else a fresh folder in the temp directory), its path printed; how far it's got goes to
//! stderr (`table::Progress`). Not here: `stills --grid` (its contact sheet is frame_compare's, in the server) and
//! `--on`/`--anywhere` (the farm, which the Rust server doesn't have).

use std::path::{Path, PathBuf};

use futures_util::StreamExt;

use crate::client::{Client, Project};
use crate::commands::agents::random_uuid;
use crate::commands::tool::{base64_decode, call_tool};
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::table::Progress;
use crate::wait::{wait_on, Waited};
use crate::words::{js_number, now_ms, to_fixed};
use crate::{err, obj, out, Fail, Res};

const STILLS_USAGE: &str = "usage: edit stills <project> <time> [<time> …] [--sweep] [--every 5] [--watermark] [--language <es|de|…>] [--out <dir>] [--json]  (times: 14, 0:14, 1:02.5, 300f)";
const FRAMES_USAGE: &str = "usage: edit frames <project> <from>-<to> [--every N] [--out <dir>] [--json], or edit frames <project> --all [--every N] [--out <dir>]  (times: 14, 0:14, 1:02.5, 300f)";
const CLIP_USAGE: &str = "usage: edit clip <project> <from>-<to> [--out <dir>] [--json]  (times: 14, 0:14, 1:02.5, 300f)";

/// Stills asked of the running Edit at once (#48: twelve one after another took 19 s).
const STILLS_AT_ONCE: usize = 3;

/// Frames asked of the server in one call (its route takes up to 48).
const BATCH: usize = 24;

/// A moment of the edit as typed: seconds, or a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    Time(f64),
    Frame(f64),
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// A time as typed: seconds, m:ss, h:mm:ss, or a frame ("300f").
pub fn parse_time(text: &str) -> Res<At> {
    let given = text.trim();
    if let Some(frame) = given
        .strip_suffix('f')
        .or_else(|| given.strip_suffix('F'))
        .filter(|frame| digits(frame))
    {
        return Ok(At::Frame(js_number(frame)));
    }
    let parts: Vec<&str> = given.split(':').collect();
    let number = |part: &&str| match part.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(part),
    };
    if parts.len() <= 3 && parts.iter().all(number) {
        let seconds = parts
            .iter()
            .fold(0.0, |sum, part| sum * 60.0 + js_number(part));
        if seconds.is_finite() {
            return Ok(At::Time(seconds));
        }
    }
    Err(Fail::new(format!(
        "{text} isn't a time: 14, 12.5, 0:14, 1:02.5 or 300f"
    )))
}

/// `toFixed(2)` with its trailing zeros gone.
fn trimmed(value: f64) -> String {
    to_fixed(value, 2).trim_end_matches('0').to_owned()
}

fn pad(text: String, most: usize) -> String {
    format!(
        "{}{text}",
        "0".repeat(most.saturating_sub(text.chars().count()))
    )
}

/// A file name's part for a time: "0m14s", "1m02.5s", "f300".
pub fn time_name(at: At) -> String {
    match at {
        At::Frame(frame) => format!("f{}", J::number_text(frame)),
        At::Time(time) => {
            let minutes = (time / 60.0).floor();
            let seconds = time - minutes * 60.0;
            let whole = if seconds.fract() == 0.0 {
                J::number_text(seconds)
            } else {
                trimmed(seconds)
            };
            let most = if whole.contains('.') { 4 } else { 2 };
            format!("{}m{}s", J::number_text(minutes), pad(whole, most))
        }
    }
}

/// A still's label for a time: "0:14", "1:02.5".
pub fn time_label(at: At, fps: f64) -> String {
    let time = match at {
        At::Frame(frame) => frame / fps.max(1.0),
        At::Time(time) => time,
    };
    let minutes = (time / 60.0).floor();
    let seconds = time - minutes * 60.0;
    let shown = if seconds.fract() == 0.0 {
        pad(J::number_text(seconds), 2)
    } else {
        pad(trimmed(seconds).trim_end_matches('.').to_owned(), 4)
    };
    format!("{}:{shown}", J::number_text(minutes))
}

/// The `LIVE:` notices `render_frame` gives when an effect was drawn live (#53).
pub fn live_notices(parts: &[J]) -> Vec<String> {
    parts
        .iter()
        .filter(|part| part.get("type").str() == Some("text"))
        .filter_map(|part| part.get("text").str())
        .flat_map(|text| text.split('\n').map(str::trim))
        .filter(|line| line.starts_with("LIVE:"))
        .map(str::to_owned)
        .collect()
}

/// A timeline graphic the sweep can tell is wrong from the project alone.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphicState {
    pub name: String,
    pub state: &'static str,
    pub detail: String,
}

/// The moments `--sweep` looks at (seconds): the middle of every clip of a coded graphic, plus one every
/// `every_minutes` across the edit; and the graphics whose render isn't of their current code (or none yet), whose
/// clips are all on hidden tracks, or whose render has no duration.
pub fn sweep_plan(project: &J, effects: &[J], every_minutes: f64) -> (Vec<f64>, Vec<GraphicState>) {
    let settings_fps = project
        .get("settings")
        .get("fps")
        .num()
        .filter(|fps| *fps != 0.0)
        .unwrap_or(30.0);
    let fps = settings_fps.max(1.0);
    let clips = project.get("clips").arr();
    let end = clips
        .iter()
        .map(|clip| {
            clip.get("start").num().unwrap_or(0.0) + clip.get("duration").num().unwrap_or(0.0)
        })
        .fold(0.0, f64::max);
    let duration = end / fps;
    let hidden: Vec<&str> = project
        .get("tracks")
        .arr()
        .iter()
        .filter(|track| track.get("hidden").is_true())
        .filter_map(|track| track.get("id").str())
        .collect();
    let mut times = Vec::new();
    let step = every_minutes.max(0.1) * 60.0;
    let mut time = 0.0;
    while time < duration {
        times.push(time.min((duration - 0.05).max(0.0)));
        time += step;
    }
    let mut states = Vec::new();
    for media in project.get("media").arr().iter().filter(|media| {
        media
            .get("effect")
            .str()
            .is_some_and(|name| !name.is_empty())
    }) {
        let name = media.get("effect").text().to_owned();
        let id = media.get("id").str();
        let mine: Vec<&J> = clips
            .iter()
            .filter(|clip| clip.get("type").str() == Some("video") && clip.get("media").str() == id)
            .collect();
        for clip in &mine {
            times.push(
                (clip.get("start").num().unwrap_or(0.0)
                    + clip.get("duration").num().unwrap_or(0.0) / 2.0)
                    / fps,
            );
        }
        if mine.is_empty() {
            continue;
        }
        let effect = effects
            .iter()
            .find(|one| one.get("name").str() == Some(name.as_str()));
        let key = media.get("effect_key").str();
        let fresh = match (key, effect) {
            (Some(key), Some(effect)) => {
                effect.get("key").str() == Some(key) || effect.get("old").str() == Some(key)
            }
            _ => false,
        };
        if !fresh {
            let detail = match (key, effect) {
                (None, _) => "no render of its current code placed yet",
                (_, None) => "its code isn't on this machine",
                _ => "its render isn't of its current code",
            };
            states.push(GraphicState {
                name: name.clone(),
                state: "unrendered",
                detail: detail.to_owned(),
            });
        }
        if mine.iter().all(|clip| {
            clip.get("track")
                .str()
                .is_some_and(|track| hidden.contains(&track))
        }) {
            let count = mine.len();
            states.push(GraphicState {
                name: name.clone(),
                state: "hidden",
                detail: format!(
                    "all {count} clip{} {} on hidden tracks",
                    if count == 1 { "" } else { "s" },
                    if count == 1 { "is" } else { "are" }
                ),
            });
        }
        if media.get("duration").num().unwrap_or(0.0) <= 0.0
            || mine
                .iter()
                .all(|clip| clip.get("duration").num().unwrap_or(0.0) <= 0.0)
        {
            states.push(GraphicState {
                name,
                state: "empty",
                detail: "its render or clips have no duration".to_owned(),
            });
        }
    }
    times.sort_by(f64::total_cmp);
    let mut kept: Vec<f64> = Vec::new();
    for time in times {
        if kept.last().is_none_or(|last| (time - last).abs() > 0.25) {
            kept.push(time.max(0.0));
        }
    }
    states.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.state.cmp(b.state)));
    (kept, states)
}

/// A fresh folder in the temp directory, named `<prefix><6 letters>` (`fs.mkdtempSync`).
pub fn fresh_dir(prefix: &str) -> Res<PathBuf> {
    let mut last = String::new();
    for _ in 0..8 {
        let tail: String = random_uuid()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(6)
            .collect();
        let dir = std::env::temp_dir().join(format!("{prefix}{tail}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) => last = error.to_string(),
        }
    }
    Err(Fail::new(format!(
        "couldn't make a folder in {}: {last}",
        std::env::temp_dir().display()
    )))
}

/// `--out <dir>` made and whole, else a fresh folder `edit-<what>-…` in the temp directory (cli_client.ts `outDir`).
pub fn out_dir(given: &Flags, what: &str) -> Res<PathBuf> {
    match given.get("out").or_else(|| given.get("o")) {
        Some(asked) => {
            let dir = std::env::current_dir().unwrap_or_default().join(asked);
            std::fs::create_dir_all(&dir)
                .map_err(|error| Fail::new(format!("{}: {error}", dir.display())))?;
            Ok(dir)
        }
        None => fresh_dir(&format!("edit-{what}-")),
    }
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `edit stills|frames|clip …`.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(match command {
            "stills" => STILLS_USAGE,
            "clip" => CLIP_USAGE,
            _ => FRAMES_USAGE,
        });
        return Ok(());
    }
    match command {
        "stills" => stills(client, &given).await,
        // A failure of frames or clip exits 1 (cli_make.ts); a wait's own code is kept.
        "clip" => clip(client, &given).await.map_err(|fail| {
            if fail.message.is_empty() {
                fail
            } else {
                fail.with_code(1)
            }
        }),
        _ => frames(client, &given).await.map_err(|fail| {
            if fail.message.is_empty() {
                fail
            } else {
                fail.with_code(1)
            }
        }),
    }
}

async fn stills(client: &Client, given: &Flags) -> Res<()> {
    given.check(
        &[
            "o",
            "out",
            "watermark",
            "language",
            "grid",
            "sweep",
            "every",
        ],
        STILLS_USAGE,
    )?;
    if given.has("grid") {
        return Err(Fail::new(
            "--grid (one contact sheet of the stills) isn't in this edit yet: the stills alone are",
        ));
    }
    let Some((project, times)) = given
        .rest
        .split_first()
        .filter(|(_, times)| !times.is_empty() || given.has("sweep"))
    else {
        return Err(Fail::new(STILLS_USAGE));
    };
    let found = client.resolve_project(project).await?;
    let live = client
        .api("GET", &format!("/api/projects/{}", encode(&found.id)), None)
        .await?
        .get("project")
        .clone();
    let settings = live.get("settings");
    let fps = settings
        .get("fps")
        .num()
        .filter(|fps| *fps != 0.0)
        .unwrap_or(30.0);
    let longest = settings
        .get("width")
        .num()
        .unwrap_or(0.0)
        .max(settings.get("height").num().unwrap_or(0.0));
    let mut ats = times
        .iter()
        .map(|time| parse_time(time))
        .collect::<Res<Vec<At>>>()?;
    let mut graphics = Vec::new();
    if given.has("sweep") {
        let every = given.get("every").map_or(5.0, |text| js_number(&text));
        if !every.is_finite() || every <= 0.0 {
            return Err(Fail::new(
                "--every is minutes between sweep frames: a positive number",
            ));
        }
        let effects = client
            .api(
                "GET",
                &format!("/api/projects/{}/effects", encode(&found.id)),
                None,
            )
            .await
            .map(|answer| answer.get("effects").arr().to_vec())
            .unwrap_or_default();
        let (swept, states) = sweep_plan(&live, &effects, every);
        graphics = states;
        ats.extend(swept.into_iter().map(At::Time));
    }
    // The same moment asked twice (once by hand, once by the sweep) is drawn once.
    let mut unique: Vec<At> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for at in ats {
        let key = match at {
            At::Frame(frame) => format!("f{}", J::number_text(frame)),
            At::Time(time) => format!("t{}", to_fixed(time, 3)),
        };
        if !seen.contains(&key) {
            seen.push(key);
            unique.push(at);
        }
    }
    if unique.is_empty() {
        return Err(Fail::new("the sweep found no frames: the edit is empty"));
    }
    let dir = match given.get("out").or_else(|| given.get("o")) {
        Some(asked) => std::env::current_dir().unwrap_or_default().join(asked),
        None => fresh_dir(&format!("edit-stills-{}-", found.short))?,
    };
    std::fs::create_dir_all(&dir)
        .map_err(|error| Fail::new(format!("{}: {error}", dir.display())))?;
    let language = given
        .get("language")
        .filter(|language| !language.is_empty());
    let watermark = given.has("watermark");
    let one = |index: usize, at: At| {
        let (found, dir, language) = (&found, &dir, &language);
        async move {
            let mut asked = obj! { "project_id" => found.id.as_str() };
            match at {
                At::Time(time) => asked.set("time", J::from(time)),
                At::Frame(frame) => asked.set("frame", J::from(frame)),
            }
            asked.set("max_size", J::from(longest));
            if watermark {
                asked.set("watermark", J::Bool(true));
            }
            if let Some(language) = language {
                asked.set("language", J::from(language.as_str()));
            }
            let parts = call_tool(client, "render_frame", asked, Some(&found.id)).await?;
            let picture = parts.iter().find(|part| {
                part.get("type").str() == Some("image") && part.get("data").str().is_some()
            });
            let Some(picture) = picture else {
                let named = times
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| time_label(at, fps));
                let said = parts
                    .first()
                    .and_then(|part| part.get("text").str())
                    .filter(|text| !text.is_empty())
                    .map(|text| format!(" ({text})"))
                    .unwrap_or_default();
                return Err(Fail::new(format!("{named}: no picture came back{said}")));
            };
            let extension = match picture.get("mimeType").text() {
                "image/jpeg" => "jpg",
                "image/webp" => "webp",
                _ => "png",
            };
            let file = dir.join(format!(
                "{}-{}{}.{extension}",
                found.short,
                language
                    .as_ref()
                    .map(|language| format!("{language}-"))
                    .unwrap_or_default(),
                time_name(at)
            ));
            let bytes = base64_decode(picture.get("data").text())
                .ok_or_else(|| Fail::new("render_frame's picture isn't base64"))?;
            std::fs::write(&file, bytes)
                .map_err(|error| Fail::new(format!("{}: {error}", file.display())))?;
            let label = time_label(at, fps);
            let mut still =
                obj! { "at" => label.as_str(), "path" => shown(&file), "label" => label.as_str() };
            let live = live_notices(&parts);
            if !live.is_empty() {
                still.set("live", J::Arr(live.into_iter().map(J::from).collect()));
            }
            Ok::<J, Fail>(still)
        }
    };
    // A few asked at once: the engine draws one at a time, but each one's live graphics, encoding and trip here
    // overlap the next one's drawing. Printed in the order given, each as soon as those before it are.
    let mut drawn = futures_util::stream::iter(unique.iter().copied().enumerate())
        .map(|(index, at)| one(index, at))
        .buffered(STILLS_AT_ONCE);
    let mut written = Vec::new();
    while let Some(still) = drawn.next().await {
        let still = still?;
        if !given.json {
            out(still.get("path").text());
            for notice in still.get("live").arr() {
                err(&format!("  {}", notice.text()));
            }
        }
        written.push(still);
    }
    if given.json {
        let mut value = obj! { "project" => found.id.as_str(), "stills" => J::Arr(written) };
        if !graphics.is_empty() {
            value.set("graphics", J::Arr(graphics.iter().map(|one| obj! { "name" => one.name.as_str(), "state" => one.state, "detail" => one.detail.as_str() }).collect()));
        }
        out(&value.pretty());
    } else {
        for graphic in &graphics {
            out(&format!(
                "{}: {} ({})",
                graphic.name, graphic.state, graphic.detail
            ));
        }
    }
    Ok(())
}

/// A project with its rate and length (frames).
struct Edit {
    project: Project,
    fps: f64,
    length: f64,
}

async fn edit_of(client: &Client, query: &str) -> Res<Edit> {
    let project = client.resolve_project(query).await?;
    let live = client
        .api(
            "GET",
            &format!("/api/projects/{}", encode(&project.id)),
            None,
        )
        .await?;
    let settings = live.get("project").get("settings");
    let fps = settings.get("fps").num().unwrap_or(30.0).max(1.0)
        * if settings.get("ntsc").is_true() {
            1000.0 / 1001.0
        } else {
            1.0
        };
    let length = live
        .get("project")
        .get("clips")
        .arr()
        .iter()
        .map(|clip| {
            clip.get("start").num().unwrap_or(0.0) + clip.get("duration").num().unwrap_or(0.0)
        })
        .fold(0.0, f64::max);
    Ok(Edit {
        project,
        fps,
        length,
    })
}

/// A stretch of the edit: frames [start, end), and its ends as typed.
#[derive(Debug, PartialEq)]
pub struct Stretch {
    pub start: f64,
    pub end: f64,
    pub from: At,
    pub to: At,
}

/// "<from>-<to>" as frames [start, end) of an edit at `fps`, `length` frames long.
pub fn stretch_of(text: &str, fps: f64, length: f64) -> Res<Stretch> {
    let parts: Vec<&str> = text.split('-').collect();
    let [from, to] = parts.as_slice() else {
        return Err(Fail::new(format!(
            "{text} isn't a stretch: <from>-<to>, as 0:10-0:20, 10-20.5 or 300f-600f"
        )));
    };
    if from.trim().is_empty() || to.trim().is_empty() {
        return Err(Fail::new(format!(
            "{text} isn't a stretch: <from>-<to>, as 0:10-0:20, 10-20.5 or 300f-600f"
        )));
    }
    let (from, to) = (parse_time(from)?, parse_time(to)?);
    let frame = |at: At| match at {
        At::Frame(frame) => frame,
        At::Time(time) => (time * fps).floor(),
    };
    let start = frame(from).max(0.0);
    let end = frame(to).min(length);
    if end <= start {
        return Err(Fail::new(format!(
            "{text}: none of the edit is there (it's {} s long)",
            to_fixed(length / fps, 1)
        )));
    }
    Ok(Stretch {
        start,
        end,
        from,
        to,
    })
}

async fn frames(client: &Client, given: &Flags) -> Res<()> {
    given.check(&["every", "all", "out", "o"], FRAMES_USAGE)?;
    let (query, stretch) = (given.rest.first(), given.rest.get(1));
    let Some(query) =
        query.filter(|_| stretch.is_some() != given.has("all") && given.rest.len() <= 2)
    else {
        return Err(Fail::new(FRAMES_USAGE));
    };
    let every_text = given.get("every").unwrap_or_else(|| "1".to_owned());
    if !digits(&every_text) || every_text.starts_with('0') {
        return Err(Fail::new("--every is how many frames apart: 1, 2, 30…"));
    }
    let every = js_number(&every_text);
    let edit = edit_of(client, query).await?;
    let (start, end) = match stretch {
        Some(stretch) => {
            let found = stretch_of(stretch, edit.fps, edit.length)?;
            (found.start, found.end)
        }
        None => (0.0, edit.length),
    };
    let mut wanted = Vec::new();
    let mut frame = start;
    while frame < end {
        wanted.push(frame);
        frame += every;
    }
    if wanted.is_empty() {
        return Err(Fail::new(format!(
            "{} has nothing on its timeline",
            edit.project.name
        )));
    }
    let dir = out_dir(given, &format!("frames-{}", edit.project.short))?;
    let mut bar = Progress::new();
    let mut made = Vec::new();
    for (index, batch) in wanted.chunks(BATCH).enumerate() {
        let at = index * BATCH;
        let first = batch.first().copied().unwrap_or(0.0);
        bar.say(
            Some(at as f64 / wanted.len() as f64),
            &format!(
                "frame {}, {at} of {} in {}",
                J::number_text(first),
                wanted.len(),
                dir.display()
            ),
        );
        let body = obj! { "frames" => J::Arr(batch.iter().map(|frame| J::from(*frame)).collect()), "dir" => shown(&dir), "prefix" => format!("{}-", edit.project.short) };
        let answer = client
            .api(
                "POST",
                &format!("/api/projects/{}/frames", encode(&edit.project.id)),
                Some(&body),
            )
            .await;
        bar.end();
        let answer = answer?;
        for (frame, file) in batch.iter().zip(answer.get("files").arr()) {
            if !given.json {
                out(file.text());
            }
            made.push(obj! { "frame" => *frame, "path" => file.clone() });
        }
    }
    if given.json {
        out(&obj! { "project" => edit.project.id.as_str(), "dir" => shown(&dir), "frames" => J::Arr(made) }.pretty());
    }
    Ok(())
}

/// A wait's share done, when its status says one.
pub fn share_of(status: &J) -> Option<f64> {
    status.get("data").get("progress").num()
}

async fn clip(client: &Client, given: &Flags) -> Res<()> {
    given.check(&["out", "o"], CLIP_USAGE)?;
    let (Some(query), Some(stretch), true) =
        (given.rest.first(), given.rest.get(1), given.rest.len() <= 2)
    else {
        return Err(Fail::new(CLIP_USAGE));
    };
    let edit = edit_of(client, query).await?;
    let Stretch {
        start,
        end,
        from,
        to,
    } = stretch_of(stretch, edit.fps, edit.length)?;
    let dir = out_dir(given, &format!("clip-{}", edit.project.short))?;
    let name = format!(
        "{} {}-{}.mp4",
        edit.project.short,
        time_name(from),
        time_name(to)
    );
    let since = now_ms().floor();
    // On this machine only, as the Export dialog's in-to-out is: no cloud copy, no Drive.
    let body = obj! { "path" => shown(&dir.join(&name)), "keepLocal" => true, "options" => obj! { "range" => J::Arr(vec![J::from(start), J::from(end)]), "chapters" => J::Arr(Vec::new()) } };
    let asked = client
        .api(
            "POST",
            &format!("/api/projects/{}/export", encode(&edit.project.id)),
            Some(&body),
        )
        .await?;
    if asked.get("cancelled").is_true() {
        return Err(Fail::new(
            "another export of it took its place before it started",
        ));
    }
    let mut bar = Progress::new();
    let query = vec![
        ("what".to_owned(), "export".to_owned()),
        ("project".to_owned(), edit.project.id.clone()),
        ("since".to_owned(), J::number_text(since)),
    ];
    let mut hear = |status: &J| bar.say(share_of(status), status.get("line").text());
    let Waited { code, outcome } = wait_on(client, &query, None, Some(&mut hear)).await;
    bar.end();
    if code != 0 {
        err(&format!("edit: {}", outcome.get("line").text()));
        return Err(Fail::silent(code));
    }
    let file = outcome
        .get("data")
        .get("path")
        .str()
        .or_else(|| asked.get("path").str())
        .unwrap_or("")
        .to_owned();
    if given.json {
        out(&obj! { "project" => edit.project.id.as_str(), "start" => start, "end" => end, "path" => file }.pretty());
    } else {
        out(&file);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times_and_stretches() {
        assert_eq!(parse_time("300f").unwrap(), At::Frame(300.0));
        assert_eq!(parse_time("1:02.5").unwrap(), At::Time(62.5));
        assert_eq!(parse_time("1:00:00").unwrap(), At::Time(3600.0));
        assert!(parse_time("1:2:3:4").is_err());
        assert!(parse_time("ten").is_err());
        assert_eq!(time_name(At::Time(14.0)), "0m14s");
        assert_eq!(time_name(At::Time(62.5)), "1m02.5s");
        assert_eq!(time_name(At::Frame(300.0)), "f300");
        assert_eq!(time_label(At::Time(62.5), 30.0), "1:02.5");
        assert_eq!(time_label(At::Frame(300.0), 30.0), "0:10");
        let stretch = stretch_of("0:10-0:20", 30.0, 900.0).unwrap();
        assert_eq!((stretch.start, stretch.end), (300.0, 600.0));
        assert!(stretch_of("40-50", 30.0, 900.0).is_err());
        assert!(stretch_of("10", 30.0, 900.0).is_err());
    }

    #[test]
    fn sweeps_graphics() {
        let project = J::parse(
            r#"{"settings":{"fps":30},"tracks":[{"id":"t2","hidden":true}],
            "clips":[{"track":"t1","start":0,"duration":9000,"type":"video","media":"m1"},{"track":"t2","start":300,"duration":60,"type":"video","media":"g1"}],
            "media":[{"id":"m1"},{"id":"g1","effect":"title","effect_key":"old","duration":2}]}"#,
        )
        .unwrap();
        let (times, states) =
            sweep_plan(&project, &[obj! { "name" => "title", "key" => "new" }], 2.0);
        assert_eq!(times, vec![0.0, 11.0, 120.0, 240.0]);
        assert_eq!(
            states.iter().map(|one| one.state).collect::<Vec<_>>(),
            vec!["hidden", "unrendered"]
        );
        assert_eq!(
            live_notices(&[obj! { "type" => "text", "text" => "ok\nLIVE: drew title live" }]),
            vec!["LIVE: drew title live"]
        );
    }
}
