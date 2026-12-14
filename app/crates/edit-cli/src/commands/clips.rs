//! `edit clips` and `edit media` (cli_clips.ts, #179): a project's timeline and footage read from a shell, through
//! the running Edit's project API (reads: neither opens the project nor starts an Edit). Timeline times are frames
//! and seconds; footage times are source seconds, `source_out` worked out from the clip's length and speed.
//!
//!   edit clips <project> [--at 12.5 | --range 10-20] [--type video] [--effect name] [--json]
//!   edit media <project> [--json]
//!
//! And `edit effect` (cli_effect.ts, #183): one coded effect read or changed. Its folder is the one the in-app
//! agent writes (`<home>/media/<project>/effects/<name>`); a change is looked at through the agent's own
//! `look_at_effect` check, put back when it fails, and only then queued through the editor's effects render route.
//!
//!   edit effect <project> <name> [show] [--json]     scene.html and the simple constants/params it can be given
//!   edit effect <project> <name> set key=value…      change matching constants in scene.html (or params.json)
//!   edit effect <project> <name> edit --file <path>  replace scene.html (`-` reads stdin)

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::table::{table_fit, width, Fit};
use crate::words::js_round;
use crate::{obj, out, Fail, Res};

const CLIPS_USAGE: &str = "usage: edit clips <project> [--at 12.5|300f] [--range 10-20|300f-600f] [--type video|audio|text|adjustment|solid|waveform] [--effect <name>] [--json]";
const MEDIA_USAGE: &str = "usage: edit media <project> [--json]";
const EFFECT_USAGE: &str = "usage: edit effect <project> <name> [show] [--json] | edit effect <project> <name> set key=value… | edit effect <project> <name> edit --file <path>";

/// "12.5", "1:02.5" or "300f" as seconds at `fps`.
pub fn time_of(text: &str, fps: f64) -> Res<f64> {
    let lower = text.to_lowercase();
    if let Some(digits) = lower.strip_prefix('f').or_else(|| lower.strip_suffix('f')) {
        if !digits.is_empty() && digits.bytes().all(|one| one.is_ascii_digit()) {
            return Ok(digits.parse::<f64>().unwrap_or(0.0) / fps);
        }
    }
    let parts: Vec<&str> = text.strip_suffix('s').unwrap_or(text).split(':').collect();
    if parts.len() > 3 || !parts.iter().all(|part| crate::words::is_decimal(part)) {
        return Err(Fail::new(format!(
            "\"{text}\" isn't a time: 12.5 seconds, 1:02.5, or 300f"
        )));
    }
    Ok(parts.iter().fold(0.0, |total, part| {
        total * 60.0 + part.parse::<f64>().unwrap_or(0.0)
    }))
}

fn fixed(value: f64) -> f64 {
    js_round(value * 1000.0) / 1000.0
}

fn num(value: &J) -> f64 {
    value.num().unwrap_or(0.0)
}

fn is_timed(clip: &J) -> bool {
    matches!(clip.get("type").str(), Some("video" | "audio"))
}

/// One clip as `edit clips` lists it.
fn clip_row(project: &J, clip: &J) -> J {
    let fps = num(project.get("settings").get("fps")).max(1.0);
    let start = num(clip.get("start"));
    let duration = num(clip.get("duration"));
    let timed = is_timed(clip);
    let media = if timed {
        project.get("media").arr().iter().find(|one| {
            one.get("id").str().is_some() && one.get("id").str() == clip.get("media").str()
        })
    } else {
        None
    };
    let mut row = obj! {
        "id" => clip.get("id").clone(), "type" => clip.get("type").clone(), "track" => clip.get("track").clone(),
        "start_frame" => start, "end_frame" => start + duration,
        "start_s" => fixed(start / fps), "end_s" => fixed((start + duration) / fps), "duration_s" => fixed(duration / fps),
    };
    if clip.has("name") {
        row.set("name", clip.get("name").clone());
    }
    if let Some(media) = media {
        row.set("media", media.get("id").clone());
        row.set("media_name", media.get("name").clone());
    }
    if timed {
        let speed = num(clip.get("speed"));
        let source_in = num(clip.get("source_in"));
        row.set("source_in_s", J::Num(fixed(source_in)));
        row.set(
            "source_out_s",
            J::Num(fixed(source_in + (duration / fps) * speed)),
        );
        row.set("speed", clip.get("speed").clone());
    }
    if clip.get("type").str() == Some("video") {
        row.set("scale", clip.get("transform").get("scale").clone());
    }
    if let Some(effect) = media
        .map(|media| media.get("effect"))
        .filter(|effect| !effect.is_null())
    {
        row.set("effect", effect.clone());
    }
    row
}

/// The clips' table: compact, with both timeline and source times on every footage row.
pub fn clips_table(rows: &[J], room: usize) -> String {
    if rows.is_empty() {
        return "No clips match".to_owned();
    }
    let shown: Vec<J> = rows
        .iter()
        .map(|row| {
            let source = if row.has("source_in_s") { format!("{}–{}s", row.get("source_in_s").cell(), row.get("source_out_s").cell()) } else { String::new() };
            let name = if row.has("name") { row.get("name").cell() } else { row.get("media_name").cell() };
            obj! {
                "id" => row.get("id").clone(), "type" => row.get("type").clone(), "track" => row.get("track").clone(),
                "timeline" => format!("{}–{}s ({}–{}f)", row.get("start_s").cell(), row.get("end_s").cell(), row.get("start_frame").cell(), row.get("end_frame").cell()),
                "media" => row.get("media").cell(), "source" => source, "speed" => row.get("speed").cell(), "scale" => row.get("scale").cell(),
                "effect" => row.get("effect").cell(), "name" => name,
            }
        })
        .collect();
    table_fit(
        &shown,
        &[
            "id", "type", "track", "timeline", "media", "source", "speed", "scale", "effect",
            "name",
        ],
        Fit {
            fit: &["name", "effect", "media"],
            room,
            drop: &[],
            middle: &[],
        },
    )
}

/// Each footage: where its file is, and which parts of its source the timeline plays.
fn media_rows(project: &J) -> Vec<J> {
    let fps = num(project.get("settings").get("fps")).max(1.0);
    let clips = project.get("clips").arr();
    project
        .get("media")
        .arr()
        .iter()
        .map(|media| {
            let used: Vec<&J> = clips.iter().filter(|clip| is_timed(clip) && clip.get("media").str().is_some() && clip.get("media").str() == media.get("id").str()).collect();
            let ranges: Vec<J> = used
                .iter()
                .map(|clip| {
                    let source_in = num(clip.get("source_in"));
                    J::Arr(vec![J::Num(fixed(source_in)), J::Num(fixed(source_in + (num(clip.get("duration")) / fps) * num(clip.get("speed"))))])
                })
                .collect();
            let unique = |values: Vec<f64>| {
                let mut seen: Vec<f64> = Vec::new();
                for value in values.into_iter().map(fixed) {
                    if !seen.contains(&value) {
                        seen.push(value);
                    }
                }
                seen.sort_by(f64::total_cmp);
                J::Arr(seen.into_iter().map(J::Num).collect())
            };
            let mut row = obj! {
                "id" => media.get("id").clone(), "name" => media.get("name").clone(), "kind" => media.get("kind").clone(),
                "duration_s" => fixed(num(media.get("duration"))), "path" => media.get("path").clone(),
                "used_source_ranges_s" => J::Arr(ranges),
                "scale" => unique(used.iter().filter(|clip| clip.get("type").str() == Some("video")).map(|clip| num(clip.get("transform").get("scale"))).collect()),
                "speed" => unique(used.iter().map(|clip| num(clip.get("speed"))).collect()),
                "clips" => used.len(),
            };
            if media.has("effect") {
                row.set("effect", media.get("effect").clone());
            }
            if media.has("cleaned_from") {
                row.set("cleaned_from", media.get("cleaned_from").clone());
            }
            row
        })
        .collect()
}

/// The media table.
pub fn media_table(rows: &[J], room: usize) -> String {
    if rows.is_empty() {
        return "No media in this project".to_owned();
    }
    let joined = |list: &J| list.arr().iter().map(J::cell).collect::<Vec<_>>().join(",");
    let shown: Vec<J> = rows
        .iter()
        .map(|row| {
            let used = row.get("used_source_ranges_s").arr().iter().map(|range| format!("{}–{}", range.at(0).cell(), range.at(1).cell())).collect::<Vec<_>>().join(", ");
            obj! {
                "id" => row.get("id").clone(), "name" => row.get("name").clone(), "kind" => row.get("kind").clone(),
                "length" => format!("{}s", row.get("duration_s").cell()), "clips" => row.get("clips").clone(), "used" => used,
                "speed" => joined(row.get("speed")), "scale" => joined(row.get("scale")), "effect" => row.get("effect").cell(), "path" => row.get("path").clone(),
            }
        })
        .collect();
    table_fit(
        &shown,
        &[
            "id", "name", "kind", "length", "clips", "used", "speed", "scale", "effect", "path",
        ],
        Fit {
            fit: &["path", "name", "used"],
            room,
            drop: &[],
            middle: &[],
        },
    )
}

async fn project_of(client: &Client, query: &str) -> Res<J> {
    let found = client.resolve_project(query).await?;
    Ok(client
        .api("GET", &format!("/api/projects/{}", encode(&found.id)), None)
        .await?
        .get("project")
        .clone())
}

/// `edit clips <project> …` or `edit media <project>`.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(if command == "clips" {
            CLIPS_USAGE
        } else {
            MEDIA_USAGE
        });
        return Ok(());
    }
    if command == "media" {
        given.check(&[], MEDIA_USAGE)?;
        let Some(query) = given.rest.first() else {
            return Err(Fail::new(MEDIA_USAGE));
        };
        let project = project_of(client, query).await?;
        let rows = media_rows(&project);
        out(&if given.json {
            obj! { "project" => project.get("id").clone(), "media" => J::Arr(rows) }.pretty()
        } else {
            media_table(&rows, width())
        });
        return Ok(());
    }
    given.check(&["at", "range", "type", "effect"], CLIPS_USAGE)?;
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(CLIPS_USAGE));
    };
    let project = project_of(client, query).await?;
    let fps = num(project.get("settings").get("fps")).max(1.0);
    let mut rows: Vec<J> = project
        .get("clips")
        .arr()
        .iter()
        .map(|clip| clip_row(&project, clip))
        .collect();
    let (at, range) = (given.get("at"), given.get("range"));
    if at.is_some() && range.is_some() {
        return Err(Fail::new("--at or --range: give one of them"));
    }
    let frames = |row: &J| (num(row.get("start_frame")), num(row.get("end_frame")));
    if let Some(at) = at {
        let frame = js_round(time_of(&at, fps)? * fps);
        rows.retain(|row| {
            let (start, end) = frames(row);
            start <= frame && frame < end
        });
    }
    if let Some(range) = range {
        let dash = range
            .char_indices()
            .skip(1)
            .find(|(_, one)| *one == '-')
            .map(|(at, _)| at);
        let Some(dash) = dash.filter(|dash| *dash + 1 < range.len()) else {
            return Err(Fail::new(
                "--range is two times joined with a dash, like 10-20 or 300f-600f",
            ));
        };
        let from = js_round(time_of(range.get(..dash).unwrap_or(""), fps)? * fps);
        let to = js_round(time_of(range.get(dash + 1..).unwrap_or(""), fps)? * fps);
        if to <= from {
            return Err(Fail::new("--range's end must be after its start"));
        }
        rows.retain(|row| {
            let (start, end) = frames(row);
            start < to && from < end
        });
    }
    if let Some(kind) = given.get("type") {
        rows.retain(|row| row.get("type").str() == Some(kind.as_str()));
    }
    if let Some(effect) = given.get("effect") {
        rows.retain(|row| row.get("effect").str() == Some(effect.as_str()));
    }
    rows.sort_by(|a, b| {
        num(a.get("start_frame"))
            .total_cmp(&num(b.get("start_frame")))
            .then_with(|| a.get("track").cell().cmp(&b.get("track").cell()))
    });
    out(&if given.json {
        obj! { "project" => project.get("id").clone(), "fps" => fps, "clips" => J::Arr(rows) }
            .pretty()
    } else {
        clips_table(&rows, width())
    });
    Ok(())
}

// ---------------------------------------------------------------- edit effect

/// A simple top-level constant an effect's page carries (`const TITLE = "…";`).
#[derive(Clone, Debug, PartialEq)]
pub struct Constant {
    pub key: String,
    pub value: J,
    /// Where `const …;` starts and ends in the page (bytes).
    pub start: usize,
    pub end: usize,
}

fn constant_pattern() -> Option<&'static Regex> {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| {
            Regex::new(r"(?:^|\n)([ \t]*const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*)([^;\n]+)(;)")
                .ok()
        })
        .as_ref()
}

/// The page's simple constants, keyed lower-case for `set`, in the order they're first found (a later one wins).
pub fn constants_in(code: &str) -> Vec<(String, Constant)> {
    let mut found: Vec<(String, Constant)> = Vec::new();
    let Some(pattern) = constant_pattern() else {
        return found;
    };
    for captures in pattern.captures_iter(code) {
        let (Some(whole), Some(key), Some(raw)) =
            (captures.get(0), captures.get(2), captures.get(3))
        else {
            continue;
        };
        let Some(value) = literal(raw.as_str().trim()) else {
            continue;
        };
        let lead = usize::from(whole.as_str().starts_with('\n'));
        let one = Constant {
            key: key.as_str().to_owned(),
            value,
            start: whole.start() + lead,
            end: whole.end(),
        };
        let lower = one.key.to_lowercase();
        match found.iter_mut().find(|(name, _)| *name == lower) {
            Some(slot) => slot.1 = one,
            None => found.push((lower, one)),
        }
    }
    found
}

/// A JSON-ish literal as a value; None when it's code rather than data (a call, a reference, a template).
fn literal(raw: &str) -> Option<J> {
    if let Ok(value) = J::parse(raw) {
        return Some(value);
    }
    let inner = raw.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut chars = inner.chars();
    let mut text = String::new();
    while let Some(one) = chars.next() {
        match one {
            '\'' => return None,
            '\\' => {
                let next = chars.next()?;
                if next == '\'' {
                    text.push('\'');
                } else {
                    text.push('\\');
                    text.push(next);
                }
            }
            '"' => text.push_str("\\\""),
            other => text.push(other),
        }
    }
    J::parse(&format!("\"{text}\"")).ok()
}

/// `key=value` as typed: JSON when it is one, else a string.
fn typed(text: &str) -> J {
    J::parse(text).unwrap_or_else(|_| J::from(text))
}

/// Replaces one constant in `code`, or None when it isn't there. `written` is JSON source for its value.
pub fn replace_constant(code: &str, key: &str, written: &str) -> Option<String> {
    let lower = key.to_lowercase();
    let found = constants_in(code)
        .into_iter()
        .find(|(name, _)| *name == lower)?
        .1;
    // The first `const <KEY> = …;` of that exact name, as the TypeScript command's own search finds it.
    let pattern = constant_pattern()?;
    let captures = pattern.captures_iter(code).find(|captures| {
        captures
            .get(2)
            .is_some_and(|name| name.as_str() == found.key)
    })?;
    let (whole, head) = (captures.get(0)?, captures.get(1)?);
    let lead = usize::from(whole.as_str().starts_with('\n'));
    Some(format!(
        "{}{}{written};{}",
        code.get(..whole.start() + lead)?,
        head.as_str(),
        code.get(whole.end()..)?
    ))
}

fn effect_dir(client: &Client, project: &str, name: &str) -> Res<PathBuf> {
    let shaped = name.len() <= 40
        && name
            .bytes()
            .next()
            .is_some_and(|one| one.is_ascii_lowercase() || one.is_ascii_digit())
        && name
            .bytes()
            .all(|one| one.is_ascii_lowercase() || one.is_ascii_digit() || one == b'-');
    if !shaped {
        return Err(Fail::new(format!(
            "an effect's name is lower-case letters, digits and hyphens: \"{name}\" isn't"
        )));
    }
    Ok(client
        .home_path()
        .join("media")
        .join(project)
        .join("effects")
        .join(name))
}

fn read_params(dir: &Path) -> J {
    match std::fs::read_to_string(dir.join("params.json"))
        .ok()
        .and_then(|text| J::parse(&text).ok())
    {
        Some(value @ J::Obj(_)) => value,
        _ => obj! {},
    }
}

/// The effect looked at as the agent's tools look at it; its words, or why it fails.
async fn look(client: &Client, project: &str, name: &str) -> Res<String> {
    let body = obj! { "jsonrpc" => "2.0", "id" => 1, "method" => "tools/call", "params" => obj! { "name" => "look_at_effect", "arguments" => obj! { "project_id" => project, "name" => name, "times" => J::Arr(vec![J::Num(0.0)]) } } };
    let answer = client
        .api(
            "POST",
            &format!("/mcp?project={}", encode(project)),
            Some(&body),
        )
        .await?;
    let error = answer.get("error");
    if !error.is_null() {
        return Err(Fail::new(
            error
                .get("message")
                .str()
                .unwrap_or("the effect check failed"),
        ));
    }
    let result = answer.get("result");
    let words = result
        .get("content")
        .arr()
        .iter()
        .filter(|part| part.get("type").str() == Some("text"))
        .map(|part| part.get("text").cell())
        .collect::<Vec<_>>()
        .join("\n");
    if result.get("isError").is_true() {
        return Err(Fail::new(if words.is_empty() {
            "the effect check failed".to_owned()
        } else {
            words
        }));
    }
    if [
        "ERRORS its page threw",
        "BREAKS THE EFFECT CONTRACT",
        "IT WON'T PLAY LIVE",
    ]
    .iter()
    .any(|line| words.contains(line))
    {
        return Err(Fail::new(words));
    }
    Ok(words)
}

fn scene_of(dir: &Path, name: &str) -> Res<PathBuf> {
    let scene = dir.join("scene.html");
    if scene.exists() {
        Ok(scene)
    } else {
        Err(Fail::new(format!(
            "no effect \"{name}\" here: effects/{name}/scene.html is missing"
        )))
    }
}

fn show(project: &str, name: &str, dir: &Path, json: bool) -> Res<()> {
    let scene = scene_of(dir, name)?;
    let code = std::fs::read_to_string(&scene)
        .map_err(|error| Fail::new(format!("{}: {error}", scene.display())))?;
    let params = read_params(dir);
    let constants = J::Obj(
        constants_in(&code)
            .into_iter()
            .map(|(_, one)| (one.key, one.value))
            .collect(),
    );
    let file = scene.to_string_lossy().into_owned();
    if json {
        out(&obj! { "project" => project, "name" => name, "file" => file.as_str(), "params" => params, "constants" => constants, "code" => code }.pretty());
        return Ok(());
    }
    let mut lines = vec![format!("{name} · {file}")];
    if !params.entries().is_empty() {
        lines.extend([String::new(), "params.json:".to_owned(), params.pretty()]);
    }
    if !constants.entries().is_empty() {
        lines.extend([String::new(), "constants:".to_owned(), constants.pretty()]);
    }
    lines.extend([String::new(), code]);
    out(&lines.join("\n"));
    Ok(())
}

async fn change(
    client: &Client,
    project: &str,
    name: &str,
    dir: &Path,
    next: Option<String>,
    sets: Vec<(String, J)>,
    json: bool,
) -> Res<()> {
    let scene = scene_of(dir, name)?;
    let before = std::fs::read_to_string(&scene)
        .map_err(|error| Fail::new(format!("{}: {error}", scene.display())))?;
    let params_path = dir.join("params.json");
    let before_params = std::fs::read_to_string(&params_path).ok();
    let mut code = next.unwrap_or_else(|| before.clone());
    let mut params = read_params(dir);
    let (mut in_code, mut in_params): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for (key, value) in sets {
        match replace_constant(&code, &key, &value.compact()) {
            Some(replaced) => {
                code = replaced;
                in_code.push(key);
            }
            None => {
                let exact = params
                    .entries()
                    .iter()
                    .map(|(one, _)| one.clone())
                    .find(|one| one.to_lowercase() == key.to_lowercase())
                    .unwrap_or(key);
                params.set(&exact, value);
                in_params.push(exact);
            }
        }
    }
    let write = |path: &Path, text: &str| {
        std::fs::write(path, text)
            .map_err(|error| Fail::new(format!("{}: {error}", path.display())))
    };
    write(&scene, &code)?;
    if !in_params.is_empty() {
        write(&params_path, &format!("{}\n", params.pretty()))?;
    }
    let checked = match look(client, project, name).await {
        Ok(words) => words,
        Err(error) => {
            let _ = std::fs::write(&scene, &before);
            match &before_params {
                None => {
                    let _ = std::fs::remove_file(&params_path);
                }
                Some(text) => {
                    let _ = std::fs::write(&params_path, text);
                }
            }
            return Err(Fail::new(format!(
                "{name} didn't pass the effect check, so the change was put back: {}",
                error.message
            )));
        }
    };
    let queued = client
        .api(
            "POST",
            &format!("/api/projects/{}/effects/render", encode(project)),
            Some(&obj! { "name" => name }),
        )
        .await?;
    let changed: Vec<String> = in_code
        .iter()
        .map(|key| format!("{key} in scene.html"))
        .chain(in_params.iter().map(|key| format!("{key} in params.json")))
        .collect();
    let words = format!(
        "{name}: {}; the effect check passes and its render is queued",
        if changed.is_empty() {
            "scene.html replaced".to_owned()
        } else {
            changed.join(", ")
        }
    );
    let value = obj! { "project" => project, "name" => name, "changed" => J::Arr(changed.iter().map(J::from).collect()), "render" => queued, "check" => checked };
    out(&if json { value.pretty() } else { words });
    Ok(())
}

/// `edit effect <project> <name> [show|set|edit] …`.
pub async fn effect(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(EFFECT_USAGE);
        return Ok(());
    }
    given.check(&["file"], EFFECT_USAGE)?;
    let [query, name, more @ ..] = given.rest.as_slice() else {
        return Err(Fail::new(EFFECT_USAGE));
    };
    let (action, rest) = match more.split_first() {
        Some((action, rest)) => (action.as_str(), rest),
        None => ("show", more),
    };
    let id = client.resolve_project(query).await?.id;
    let dir = effect_dir(client, &id, name)?;
    match action {
        "show" if rest.is_empty() => show(&id, name, &dir, given.json),
        "edit" if rest.is_empty() => {
            let Some(file) = given.get("file") else {
                return Err(Fail::new(
                    "edit --file <path> names the new scene.html (`-` reads stdin)",
                ));
            };
            let code = if file == "-" {
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|error| Fail::new(format!("stdin: {error}")))?;
                text
            } else {
                std::fs::read_to_string(&file)
                    .map_err(|error| Fail::new(format!("{file}: {error}")))?
            };
            if !code.contains("window.ready") || !code.contains("window.seek") {
                return Err(Fail::new("an effect's scene.html must define window.ready and window.seek (the effect check looks for them)"));
            }
            change(client, &id, name, &dir, Some(code), Vec::new(), given.json).await
        }
        "set" => {
            if rest.is_empty() {
                return Err(Fail::new("set takes key=value pairs"));
            }
            let mut sets = Vec::new();
            for one in rest {
                match one.find('=') {
                    Some(at) if at > 0 => sets.push((
                        one.get(..at).unwrap_or("").to_owned(),
                        typed(one.get(at + 1..).unwrap_or("")),
                    )),
                    _ => return Err(Fail::new(format!("\"{one}\" isn't key=value"))),
                }
            }
            change(client, &id, name, &dir, None, sets, given.json).await
        }
        _ => Err(Fail::new(EFFECT_USAGE)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_changes_an_effects_constants() {
        let code =
            "<script>\nconst TITLE = 'Day one';\n  const SIZE = 42;\nconst f = make();\n</script>";
        let found = constants_in(code);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].1.value, J::from("Day one"));
        assert_eq!(found[1].1.key, "SIZE");
        let changed = replace_constant(code, "title", "\"Day two\"").unwrap();
        assert_eq!(changed, "<script>\nconst TITLE = \"Day two\";\n  const SIZE = 42;\nconst f = make();\n</script>");
        assert_eq!(replace_constant(code, "f", "1"), None);
        assert_eq!(typed("12"), J::Num(12.0));
        assert_eq!(typed("red"), J::from("red"));
    }

    #[test]
    fn lists_clips_with_timeline_and_source_times() {
        let project = obj! {
            "id" => "p1", "settings" => obj! { "fps" => 30 },
            "media" => J::Arr(vec![obj! { "id" => "m1", "name" => "cam.mp4", "kind" => "video", "duration" => 60, "path" => "/f/cam.mp4" }]),
            "clips" => J::Arr(vec![obj! { "id" => "c1", "type" => "video", "track" => "v1", "start" => 30, "duration" => 60, "media" => "m1", "source_in" => 4, "speed" => 1, "transform" => obj! { "scale" => 1.2 } }]),
        };
        let row = clip_row(&project, project.get("clips").at(0));
        assert_eq!(row.get("source_out_s").num(), Some(6.0));
        let text = clips_table(&[row], 80);
        assert!(text.contains("1–3s (30–90f)"), "{text}");
        assert_eq!(time_of("300f", 30.0).unwrap(), 10.0);
        let media = media_rows(&project);
        assert_eq!(media[0].get("used_source_ranges_s").compact(), "[[4,6]]");
    }
}
