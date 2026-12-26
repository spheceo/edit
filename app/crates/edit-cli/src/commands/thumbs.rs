//! `edit thumbs`, `edit thumb`, `edit ideas` and `edit idea` (cli_thumbs.ts, cli_ideas.ts): the window's Thumbnails
//! and Ideas from a shell, on their routes, through this machine's running Edit.
//!
//!   thumbs                                     the team's thumbnails: id, title, channel, what it's doing, last change
//!   thumb new "<idea>" [<picture>…] [--project <id> | --channel <name>]
//!                                              a new one as the window's New makes it (titled for the project, else
//!                                              the idea; the idea its guide, the pictures its references), Claude's
//!                                              turn followed to its end, then saved
//!   thumb <id> "<instruction>" [<picture>…]   a message to its Claude (pictures beside it), followed, then saved
//!   thumb <id> [save | stop]                   its title, guide, versions and Claude's last words; saved; stopped
//!   ideas                                      the ideas this person works on
//!   idea new <link>… ["<angle>"] [--channel <name>]
//!                                              an idea a link, repackaged by its Claude (followed), its titles printed
//!   idea <id> ["<message>" | stop]             one idea; a message to its Claude, followed; its turn stopped
//!   overlay <picture> --name "<name>" [--id <id>] [--note "<where it goes>"]
//!                                              one of the team's overlays, added for everyone (an id it has already:
//!                                              that overlay changed), then looked up in the cloud's list
//!
//! A thumbnail or idea is named by its id, a part of it (its start, 3+ letters; any part, 5+), or its title (whole,
//! else a part only it has). What's saved lands in --out (else a fresh temp folder), its path printed; what Claude is
//! on goes to stderr. Any failure exits 1. `--on`/`--anywhere` (the farm) aren't in the Rust server.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use crate::client::Client;
use crate::commands::make::out_dir;
use crate::commands::teaching::match_channel;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::table::{table_fit, width, Fit, Progress};
use crate::words::{ago_of, js_round, now_ms};
use crate::{err, obj, out, Fail, Res};

const THUMB_USAGE: &str = "usage: edit thumbs [--json]
       edit thumb new \"<idea>\" [<picture>…] [--project <id> | --channel <name>] [--out <dir>] [--json]
       edit thumb <id|title> \"<instruction>\" [<picture>…] [--out <dir>] [--json]
       edit thumb <id|title> [save [--out <dir>] | stop] [--json]";
const IDEA_USAGE: &str = "usage: edit ideas [--json]
       edit idea new <link>… [\"<angle>\"] [--channel <name>] [--json]
       edit idea <id|title> \"<message>\" [--json]
       edit idea <id|title> [stop] [--json]";
const OVERLAY_USAGE: &str =
    "usage: edit overlay <picture> --name \"<name>\" [--id <id>] [--note \"<where it goes>\"] [--json]";

/// How often a turn is looked at, and how long a message has to show as its turn before it's said not to have started.
const LOOK: Duration = Duration::from_secs(2);
const START_MS: f64 = 60_000.0;

/// `edit thumbs|thumb|ideas|idea …`; every failure exits 1.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    let ideas = matches!(command, "ideas" | "idea");
    if given.want_help() {
        out(match command {
            "overlay" => OVERLAY_USAGE,
            _ if ideas => IDEA_USAGE,
            _ => THUMB_USAGE,
        });
        return Ok(());
    }
    let done = match command {
        "thumbs" => list(client, &given, "thumbnails", THUMB_USAGE).await,
        "ideas" => list(client, &given, "ideas", IDEA_USAGE).await,
        "idea" => idea(client, &given).await,
        "overlay" => overlay(client, &given).await,
        _ => thumb(client, &given).await,
    };
    done.map_err(|fail| {
        if fail.message.is_empty() {
            fail
        } else {
            fail.with_code(1)
        }
    })
}

fn doing(summary: &J) -> String {
    match summary.get("run").text() {
        "running" | "queued" => summary
            .get("step")
            .str()
            .unwrap_or(summary.get("run").text())
            .to_owned(),
        "failed" => format!("failed: {}", summary.get("step").str().unwrap_or("?")),
        _ => String::new(),
    }
}

fn channel_of(key: &J, names: &[(String, String)]) -> String {
    key.str()
        .map(|key| {
            names
                .iter()
                .find(|(one, _)| one == key)
                .map_or_else(|| key.to_owned(), |(_, title)| title.clone())
        })
        .unwrap_or_default()
}

/// `edit thumbs`: a line each; the title cut first, then what it's doing, its channel by name.
pub fn thumbs_table(rows: &[J], names: &[(String, String)], room: usize) -> String {
    if rows.is_empty() {
        return "No thumbnails yet (edit thumb new \"<idea>\" makes one)".to_owned();
    }
    let shown: Vec<J> = rows
        .iter()
        .map(|row| {
            let summary = row.get("summary");
            obj! { "id" => row.get("id").clone(), "title" => summary.get("title").clone(), "channel" => channel_of(summary.get("channel"), names), "doing" => doing(summary), "changed" => ago_of(row.get("updatedAt")) }
        })
        .collect();
    table_fit(
        &shown,
        &["id", "title", "channel", "doing", "changed"],
        Fit {
            fit: &["title", "doing", "channel"],
            room,
            drop: &["doing", "channel"],
            middle: &[],
        },
    )
}

/// `edit ideas`: a line each; the title cut first, then what Claude is doing, its status, its channel by name.
pub fn ideas_table(rows: &[J], names: &[(String, String)], room: usize) -> String {
    if rows.is_empty() {
        return "No ideas yet (edit idea new <link> makes one)".to_owned();
    }
    let shown: Vec<J> = rows
        .iter()
        .map(|row| {
            let summary = row.get("summary");
            let status = row.get("place").get("list").str().map_or_else(|| summary.get("status").cell(), str::to_owned);
            obj! { "id" => row.get("id").clone(), "title" => summary.get("title").clone(), "channel" => channel_of(summary.get("channel"), names), "status" => status, "doing" => doing(summary), "changed" => ago_of(row.get("updatedAt")) }
        })
        .collect();
    table_fit(
        &shown,
        &["id", "title", "channel", "status", "doing", "changed"],
        Fit {
            fit: &["title", "doing", "status", "channel"],
            room,
            drop: &["doing", "channel", "status"],
            middle: &[],
        },
    )
}

async fn list(client: &Client, given: &Flags, what: &str, usage: &str) -> Res<()> {
    given.check(&[], usage)?;
    if !given.rest.is_empty() {
        return Err(Fail::new(usage));
    }
    let path = format!("/api/{what}");
    let (rows, names) = tokio::join!(client.api("GET", &path, None), client.channel_names());
    let rows = rows?.get(what).arr().to_vec();
    out(&if given.json {
        J::Arr(rows).pretty()
    } else if what == "ideas" {
        ideas_table(&rows, &names, width())
    } else {
        thumbs_table(&rows, &names, width())
    });
    Ok(())
}

/// The row `reference` names among `rows`: its id, a part of it, or its title (whole, else a part of only one).
pub fn pick<'a>(reference: &str, rows: &'a [J]) -> Vec<&'a J> {
    let want = reference.trim().to_lowercase();
    let long = want.chars().count();
    let title = |row: &J| row.get("summary").get("title").text().to_lowercase();
    let in_tier = |tier: usize, row: &J| match tier {
        0 => row.get("id").str() == Some(reference),
        1 => {
            long >= 3
                && (row.get("id").text().starts_with(&want)
                    || (long >= 5 && row.get("id").text().contains(&want)))
        }
        2 => title(row) == want,
        _ => long >= 3 && title(row).contains(&want),
    };
    (0..4)
        .map(|tier| {
            rows.iter()
                .filter(|row| in_tier(tier, row))
                .collect::<Vec<_>>()
        })
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

async fn resolve(client: &Client, reference: &str, what: &str) -> Res<J> {
    let id = super::devices::linked_id(reference, what);
    let reference = id.as_deref().unwrap_or(reference);
    let rows = client
        .api("GET", &format!("/api/{what}"), None)
        .await?
        .get(what)
        .arr()
        .to_vec();
    let found = pick(reference, &rows);
    let (one, many) = if what == "ideas" {
        ("idea", "ideas")
    } else {
        ("thumbnail", "thumbnails")
    };
    match found.as_slice() {
        [row] => Ok((*row).clone()),
        [] => Err(Fail::new(format!(
            "no {one} matches \"{reference}\" (edit {many} lists them)"
        ))),
        _ => {
            let rows: Vec<J> = found.iter().map(|row| (*row).clone()).collect();
            let shown = if what == "ideas" {
                ideas_table(&rows, &[], width())
            } else {
                thumbs_table(&rows, &[], width())
            };
            Err(Fail::new(format!(
                "\"{reference}\" could be {} {many}:\n{shown}",
                found.len()
            )))
        }
    }
}

/// The one channel `--channel` names, by key.
async fn named_channel(client: &Client, named: &str) -> Res<String> {
    let list = client
        .api("GET", "/api/channels", None)
        .await?
        .get("channels")
        .arr()
        .to_vec();
    match match_channel(named, &list).as_slice() {
        [one] => Ok(one.get("key").cell()),
        [] => Err(Fail::new(format!("no channel matches \"{named}\""))),
        many => Err(Fail::new(format!(
            "\"{named}\" could be {}",
            many.iter()
                .map(|one| one.get("title").cell())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// A picture's type by its name, when it's one a thumbnail takes.
fn picture_type(word: &str) -> Option<&'static str> {
    let lower = word.to_lowercase();
    let extension = Path::new(&lower)
        .extension()
        .and_then(|one| one.to_str())
        .unwrap_or("");
    match extension {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// A message's words and the pictures given beside them (any word that's a picture file here, made whole).
pub fn message_of(words: &[String]) -> (String, Vec<String>) {
    let is_picture = |word: &String| picture_type(word).is_some() && Path::new(word).exists();
    let text = words
        .iter()
        .filter(|word| !is_picture(word))
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned();
    let pictures = words
        .iter()
        .filter(|word| is_picture(word))
        .map(|word| {
            std::env::current_dir()
                .unwrap_or_default()
                .join(word)
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    (text, pictures)
}

async fn thumb(client: &Client, given: &Flags) -> Res<()> {
    let Some((reference, words)) = given.rest.split_first() else {
        return Err(Fail::new(THUMB_USAGE));
    };
    if reference == "new" {
        return make_thumb(client, given, words).await;
    }
    given.check(&["out", "o"], THUMB_USAGE)?;
    let row = resolve(client, reference, "thumbnails").await?;
    let id = row.get("id").cell();
    match words {
        [] => show_thumb(client, given, &id).await,
        [save] if save == "save" => {
            let thumb = client
                .api("GET", &format!("/api/thumbnails/{}", encode(&id)), None)
                .await?
                .get("thumb")
                .clone();
            if thumb.get("design").get("layers").arr().is_empty() {
                return Err(Fail::new(format!(
                    "{} has nothing on it yet",
                    thumb.get("title").text()
                )));
            }
            let file = save_to(client, given, &thumb).await?;
            out(&if given.json {
                obj! { "id" => id.as_str(), "path" => file.as_str() }.compact()
            } else {
                file
            });
            Ok(())
        }
        [stop] if stop == "stop" => {
            let answer = client
                .api(
                    "POST",
                    &format!("/api/thumbnails/{}/stop", encode(&id)),
                    None,
                )
                .await?;
            let stopped = answer.get("stopped").is_true();
            let title = row.get("summary").get("title").text();
            out(&if given.json {
                obj! { "id" => id.as_str(), "stopped" => stopped }.compact()
            } else if stopped {
                format!("Stopped Claude on {title}")
            } else {
                format!("Claude wasn't working on {title}")
            });
            Ok(())
        }
        _ => {
            let (text, pictures) = message_of(words);
            ask(client, given, &id, &text, &pictures).await
        }
    }
}

async fn make_thumb(client: &Client, given: &Flags, words: &[String]) -> Res<()> {
    given.check(&["project", "channel", "out", "o"], THUMB_USAGE)?;
    let (idea, pictures) = message_of(words);
    if idea.is_empty() && pictures.is_empty() {
        return Err(Fail::new(THUMB_USAGE));
    }
    if given.has("project") && given.has("channel") {
        return Err(Fail::new("--project gives its channel: one or the other"));
    }
    let mut title = js_slice(idea.split('\n').next().unwrap_or(""), 120);
    let mut channel: Option<String> = None;
    if let Some(of) = given.get("project") {
        let found = client.resolve_project(&of).await?;
        let projects = client.api("GET", "/api/host/projects", None).await?;
        channel = projects
            .get("projects")
            .arr()
            .iter()
            .find(|one| one.get("id").str() == Some(found.id.as_str()))
            .and_then(|one| one.get("channel").str())
            .map(str::to_owned);
        title = found.name;
    }
    if let Some(named) = given.get("channel") {
        channel = Some(named_channel(client, &named).await?);
    }
    let title = if title.is_empty() {
        "Thumbnail".to_owned()
    } else {
        title
    };
    let mut body = obj! { "title" => title.as_str(), "brief" => idea.as_str() };
    if let Some(channel) = channel {
        body.set("channel", J::from(channel));
    }
    let id = client
        .api("POST", "/api/thumbnails", Some(&body))
        .await?
        .get("id")
        .cell();
    if !given.json {
        err(&format!("edit: made {id} ({title})"));
    }
    ask(
        client,
        given,
        &id,
        &make_from(&idea, !pictures.is_empty()),
        &pictures,
    )
    .await
}

/// A new thumbnail's first message, as the window's New asks it (lib/chatQuotes.ts `makeFrom`): its guide quoted, then
/// what's asked. A ” of the guide's own never closes the quote early.
fn make_from(guide: &str, pictures: bool) -> String {
    if guide.is_empty() {
        return "Make it from these reference pictures.".to_owned();
    }
    format!(
        "Quoted from the guide:\n“{}”\n\nMake it from the guide{}.",
        guide.replace('”', "\""),
        if pictures {
            ", with these reference pictures"
        } else {
            ""
        }
    )
}

/// The first `units` UTF-16 units of `text` (a JS `slice(0, units)`), a half pair dropped.
fn js_slice(text: &str, units: usize) -> String {
    char::decode_utf16(text.encode_utf16().take(units))
        .filter_map(Result::ok)
        .collect()
}

/// `edit overlay <picture>`: one of the team's overlays added (or the one of that id changed), then asked for by its id,
/// so it's said to be there only when the cloud's list has it. The picture itself comes from this computer's copy
/// (thumbnails/assets.rs `cached`); that it reached the cloud is the upload's own answer.
async fn overlay(client: &Client, given: &Flags) -> Res<()> {
    given.check(&["name", "id", "note"], OVERLAY_USAGE)?;
    let (Some(name), [file]) = (given.get("name"), given.rest.as_slice()) else {
        return Err(Fail::new(OVERLAY_USAGE));
    };
    let Some(kind) = picture_type(file) else {
        return Err(Fail::new(format!("{file} isn't a JPEG, PNG or WebP")));
    };
    let picture = std::fs::read(file).map_err(|error| Fail::new(format!("{file}: {error}")))?;
    let mut path = format!("/api/thumbnails/assets?kind=overlay&name={}", encode(&name));
    for one in ["id", "note"] {
        if let Some(value) = given.get(one) {
            path.push_str(&format!("&{one}={}", encode(&value)));
        }
    }
    let (answer, _) = client
        .api_upload("POST", &path, Some((&picture, kind)))
        .await?;
    let answer = J::parse(&String::from_utf8_lossy(&answer))
        .map_err(|error| Fail::new(format!("the overlay's answer isn't JSON: {error}")))?;
    let asset = answer.get("asset");
    let id = asset.get("id").cell();
    let (kept, _) = client
        .api_bytes(
            "GET",
            &format!("/api/thumbnails/assets/{}/file", encode(&id)),
            None,
            Duration::from_secs(60),
        )
        .await?;
    if kept != picture {
        return Err(Fail::new(format!(
            "{id} was added, but reading it back gave another picture"
        )));
    }
    out(&if given.json {
        asset.compact()
    } else {
        format!("{id} · {name}: every thumbnail can use it")
    });
    Ok(())
}

/// Claude's words from this turn (its last since `asked`), else its run's.
fn said_since(item: &J, asked: f64) -> String {
    let chat = item.get("chat").arr();
    chat.iter()
        .rev()
        .find(|turn| {
            turn.get("role").str() == Some("claude")
                && turn.get("at").num().unwrap_or(0.0) >= asked - 5_000.0
        })
        .map_or_else(
            || item.get("run").get("said").str().unwrap_or("").to_owned(),
            |turn| turn.get("text").cell(),
        )
}

/// A message to its Claude with `pictures` beside it, its turn followed to the end, then the thumbnail saved.
async fn ask(client: &Client, given: &Flags, id: &str, text: &str, pictures: &[String]) -> Res<()> {
    let at = encode(id);
    let mut images = Vec::new();
    for file in pictures {
        let bytes = std::fs::read(file).map_err(|error| Fail::new(format!("{file}: {error}")))?;
        let name = Path::new(file)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = picture_type(file).unwrap_or("image/png");
        let (answer, _) = client
            .api_upload(
                "POST",
                &format!("/api/thumbnails/{at}/images?name={}", encode(&name)),
                Some((&bytes, kind)),
            )
            .await?;
        let image = J::parse(&String::from_utf8_lossy(&answer))
            .map_err(|error| Fail::new(format!("the picture's answer isn't JSON: {error}")))?;
        images.push(image.get("image").get("id").clone());
    }
    let asked = now_ms();
    client
        .api(
            "POST",
            &format!("/api/thumbnails/{at}/chat"),
            Some(&obj! { "text" => text, "images" => J::Arr(images) }),
        )
        .await?;
    let path = format!("/api/thumbnails/{at}");
    let thumb = follow(
        || async { Ok(client.api("GET", &path, None).await?.get("thumb").clone()) },
        asked,
    )
    .await?;
    let run = thumb.get("run");
    let said = said_since(&thumb, asked);
    let state = run.get("state").text();
    if matches!(state, "failed" | "stopped") {
        if given.json {
            out(&obj! { "id" => id, "state" => state, "error" => run.get("error").clone(), "said" => said.as_str() }.pretty());
        } else {
            let how = if state == "failed" {
                format!("failed: {}", run.get("error").str().unwrap_or("?"))
            } else {
                "was stopped".to_owned()
            };
            err(&format!(
                "edit: Claude's turn {how}{}",
                if said.is_empty() {
                    String::new()
                } else {
                    format!("\n{said}")
                }
            ));
        }
        return Err(Fail::silent(1));
    }
    if !given.json && !said.is_empty() {
        err(&said);
    }
    let file = if thumb.get("design").get("layers").arr().is_empty() {
        None
    } else {
        Some(save_to(client, given, &thumb).await?)
    };
    if given.json {
        out(&obj! { "id" => id, "state" => run.get("state").clone(), "said" => said.as_str(), "path" => file }.pretty());
    } else if let Some(file) = file {
        out(&file);
    } else {
        err("edit: nothing on it yet to save");
    }
    Ok(())
}

/// Follows Claude's turn on a thumbnail or an idea (`look` reads it) asked at `asked` to its end: done, failed or
/// stopped. What it's on is said as it goes.
pub async fn follow<F, Fut>(look: F, asked: f64) -> Res<J>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Res<J>>,
{
    let mut bar = Progress::new();
    let ended = loop {
        let now = match look().await {
            Ok(now) => now,
            Err(fail) => break Err(fail),
        };
        let run = now.get("run");
        let started = run.get("startedAt").num().unwrap_or(0.0);
        let ours = !run.is_null() && started >= asked - 2_000.0;
        let state = run.get("state").text();
        if ours && !matches!(state, "queued" | "running") {
            break Ok(now);
        }
        if !ours && now_ms() - asked > START_MS {
            break Err(Fail::new(format!(
                "Claude didn't start within {} s (edit logs says why)",
                J::number_text(START_MS / 1000.0)
            )));
        }
        let on = if ours {
            let step = if state == "queued" {
                "waiting its turn".to_owned()
            } else {
                run.get("step").str().unwrap_or("working").to_owned()
            };
            format!(
                "{step} · {} s",
                J::number_text(js_round((now_ms() - started) / 1000.0))
            )
        } else {
            "starting".to_owned()
        };
        bar.say(None, &on);
        tokio::time::sleep(LOOK).await;
    };
    bar.end();
    ended
}

/// The thumbnail as it's drawn now, written into --out (or a fresh folder) as `<title>[ <version>].png`: its path.
async fn save_to(client: &Client, given: &Flags, thumb: &J) -> Res<String> {
    let id = thumb.get("id").cell();
    let (bytes, kind) = client
        .api_bytes(
            "GET",
            &format!("/api/thumbnails/{}/render", encode(&id)),
            None,
            Duration::from_secs(600),
        )
        .await?;
    let dir = out_dir(given, "thumb")?;
    let cleaned: String = thumb
        .get("title")
        .text()
        .chars()
        .map(|one| {
            if one.is_alphanumeric() || matches!(one, ' ' | '_' | '-') {
                one
            } else {
                ' '
            }
        })
        .collect();
    let stem: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect();
    let stem = if stem.trim().is_empty() {
        id.clone()
    } else {
        stem.trim_end().to_owned()
    };
    let version = thumb.get("activeVersion").str().map(|active| {
        thumb
            .get("versions")
            .arr()
            .iter()
            .find(|one| one.get("id").str() == Some(active))
            .and_then(|one| one.get("name").str())
            .unwrap_or("")
            .to_owned()
    });
    let named = match version {
        Some(name) => format!("{stem} {name}").trim_end().to_owned(),
        None => stem,
    };
    let extension = match kind.as_str() {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        _ => "png",
    };
    let file = dir.join(format!("{named}.{extension}"));
    std::fs::write(&file, bytes)
        .map_err(|error| Fail::new(format!("{}: {error}", file.display())))?;
    Ok(file.to_string_lossy().into_owned())
}

fn changed_ago(item: &J) -> String {
    let ago = ago_of(item.get("updatedAt"));
    if ago.is_empty() {
        "?".to_owned()
    } else {
        ago
    }
}

fn working(item: &J) -> Option<String> {
    let run = item.get("run");
    matches!(run.get("state").text(), "running" | "queued").then(|| {
        format!(
            "Claude: {}",
            run.get("step").str().unwrap_or(run.get("state").text())
        )
    })
}

/// `edit thumb <id>`'s words.
pub fn thumb_text(thumb: &J, names: &[(String, String)]) -> String {
    let channel = thumb
        .get("channel")
        .str()
        .map(|_| format!(" · {}", channel_of(thumb.get("channel"), names)))
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{} · {}{channel} · changed {} ago",
        thumb.get("title").text(),
        thumb.get("id").text(),
        changed_ago(thumb)
    )];
    let brief = thumb.get("brief").text();
    if !brief.is_empty() {
        lines.push(format!("Guide: {brief}"));
    }
    let versions: Vec<String> = thumb
        .get("versions")
        .arr()
        .iter()
        .map(|one| {
            let id = one.get("id").str();
            format!(
                "{}{}{}",
                one.get("name").text(),
                if id.is_some() && id == thumb.get("activeVersion").str() {
                    " (showing)"
                } else {
                    ""
                },
                if id.is_some() && id == thumb.get("finalVersion").str() {
                    " (final)"
                } else {
                    ""
                }
            )
        })
        .collect();
    let open = thumb
        .get("comments")
        .arr()
        .iter()
        .filter(|one| !one.has("settled"))
        .count();
    lines.push(format!(
        "{} layers, {} pictures{}{}",
        thumb.get("design").get("layers").arr().len(),
        thumb.get("images").arr().len(),
        if versions.is_empty() {
            String::new()
        } else {
            format!(" · versions {}", versions.join(", "))
        },
        if open == 0 {
            String::new()
        } else {
            format!(" · {open} open comment{}", if open == 1 { "" } else { "s" })
        }
    ));
    lines.extend(working(thumb));
    if let Some(last) = thumb
        .get("chat")
        .arr()
        .iter()
        .rev()
        .find(|turn| turn.get("role").str() == Some("claude"))
    {
        lines.push(format!("Claude said: {}", last.get("text").text()));
    }
    lines.join("\n")
}

async fn show_thumb(client: &Client, given: &Flags, id: &str) -> Res<()> {
    let path = format!("/api/thumbnails/{}", encode(id));
    let (thumb, names) = tokio::join!(client.api("GET", &path, None), client.channel_names());
    let thumb = thumb?.get("thumb").clone();
    out(&if given.json {
        thumb.pretty()
    } else {
        thumb_text(&thumb, &names)
    });
    Ok(())
}

// ---------------------------------------------------------------- ideas

async fn idea(client: &Client, given: &Flags) -> Res<()> {
    let Some((reference, words)) = given.rest.split_first() else {
        return Err(Fail::new(IDEA_USAGE));
    };
    if reference == "new" {
        return make_ideas(client, given, words).await;
    }
    given.check(&[], IDEA_USAGE)?;
    let row = resolve(client, reference, "ideas").await?;
    let id = row.get("id").cell();
    match words {
        [] => show_idea(client, given, &id).await,
        [stop] if stop == "stop" => {
            let stopped = client
                .api("POST", &format!("/api/ideas/{}/stop", encode(&id)), None)
                .await?
                .get("stopped")
                .is_true();
            let title = row.get("summary").get("title").text();
            out(&if given.json {
                obj! { "id" => id.as_str(), "stopped" => stopped }.compact()
            } else if stopped {
                format!("Stopped Claude on {title}")
            } else {
                format!("Claude wasn't working on {title}")
            });
            Ok(())
        }
        _ => {
            let asked = now_ms();
            client
                .api(
                    "POST",
                    &format!("/api/ideas/{}/chat", encode(&id)),
                    Some(&obj! { "text" => words.join(" ") }),
                )
                .await?;
            if ended(client, given, &id, asked).await? {
                Ok(())
            } else {
                Err(Fail::silent(1))
            }
        }
    }
}

async fn make_ideas(client: &Client, given: &Flags, words: &[String]) -> Res<()> {
    given.check(&["channel"], IDEA_USAGE)?;
    let is_link = |word: &String| {
        let lower = word.to_lowercase();
        lower.starts_with("http://") || lower.starts_with("https://")
    };
    let links: Vec<&String> = words.iter().filter(|word| is_link(word)).collect();
    let steer = words
        .iter()
        .filter(|word| !is_link(word))
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned();
    if links.is_empty() {
        return Err(Fail::new(IDEA_USAGE));
    }
    let mut body = obj! { "links" => links.iter().map(|one| one.as_str()).collect::<Vec<_>>().join("\n"), "steer" => steer };
    if let Some(named) = given.get("channel") {
        body.set("channel", J::from(named_channel(client, &named).await?));
    }
    let asked = now_ms();
    let made = client.api("POST", "/api/ideas", Some(&body)).await?;
    let refused = made.get("refused").arr();
    for one in refused {
        let again = one
            .get("id")
            .str()
            .map(|id| format!(" (edit idea {id})"))
            .unwrap_or_default();
        err(&format!(
            "edit: {}: {}{again}",
            one.get("link").text(),
            one.get("why").text()
        ));
    }
    let mut all_done = refused.is_empty();
    for one in made.get("ideas").arr() {
        all_done &= ended(client, given, one.get("id").text(), asked).await?;
    }
    if all_done {
        Ok(())
    } else {
        Err(Fail::silent(1))
    }
}

/// Its turn followed to the end, then its answer and titles said: whether it ended done.
async fn ended(client: &Client, given: &Flags, id: &str, asked: f64) -> Res<bool> {
    let path = format!("/api/ideas/{}", encode(id));
    let idea = follow(
        || async { Ok(client.api("GET", &path, None).await?.get("idea").clone()) },
        asked,
    )
    .await?;
    let run = idea.get("run");
    let said = said_since(&idea, asked);
    let main = idea.get("main").str();
    let titles: Vec<String> = idea
        .get("titles")
        .arr()
        .iter()
        .map(|one| {
            format!(
                "{}{}",
                if one.get("id").str().is_some() && one.get("id").str() == main {
                    "* "
                } else {
                    "  "
                },
                one.get("text").text()
            )
        })
        .collect();
    let state = run.get("state").text();
    if given.json {
        out(&obj! { "id" => id, "state" => state, "error" => run.get("error").clone(), "said" => said.as_str(), "titles" => idea.get("titles").clone(), "main" => idea.get("main").clone() }.pretty());
    } else {
        let how = match state {
            "done" => "done".to_owned(),
            "failed" => format!("failed: {}", run.get("error").str().unwrap_or("?")),
            other => other.to_owned(),
        };
        let mut lines = vec![format!("{id} · {how}")];
        if !said.is_empty() {
            lines.push(said);
        }
        lines.extend(titles);
        out(&lines.join("\n"));
    }
    Ok(state == "done")
}

/// `edit idea <id>`'s words.
pub fn idea_text(idea: &J, id: &str, names: &[(String, String)]) -> String {
    let main = idea.get("main").str();
    let titles = idea.get("titles").arr();
    let title = titles
        .iter()
        .find(|one| one.get("id").str().is_some() && one.get("id").str() == main)
        .and_then(|one| one.get("text").str())
        .or_else(|| idea.get("sources").at(0).get("title").str())
        .unwrap_or(id);
    let channel = idea
        .get("channel")
        .str()
        .map(|_| format!(" · {}", channel_of(idea.get("channel"), names)))
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{title} · {id}{channel} · {} · changed {} ago",
        idea.get("status").text(),
        changed_ago(idea)
    )];
    if titles.len() > 1 {
        lines.push("Titles (* the card's):".to_owned());
        lines.extend(titles.iter().map(|one| {
            format!(
                "{}{}",
                if one.get("id").str().is_some() && one.get("id").str() == main {
                    "* "
                } else {
                    "  "
                },
                one.get("text").text()
            )
        }));
    }
    for (key, label) in [
        ("thumbnailGuide", "Thumbnail guide"),
        ("summary", "Summary"),
    ] {
        let text = idea.get(key).text();
        if !text.is_empty() {
            lines.push(format!("{label}: {text}"));
        }
    }
    let card = idea.get("card");
    if !card.is_null() {
        lines.push(format!(
            "Card: {} ({})",
            card.get("url").text(),
            card.get("list").text()
        ));
    }
    lines.extend(working(idea));
    if let Some(skipped) = idea.get("skipped").str() {
        lines.push(format!("Not repackaged: {skipped}"));
    }
    lines.join("\n")
}

async fn show_idea(client: &Client, given: &Flags, id: &str) -> Res<()> {
    let path = format!("/api/ideas/{}", encode(id));
    let (idea, names) = tokio::join!(client.api("GET", &path, None), client.channel_names());
    let idea = idea?.get("idea").clone();
    out(&if given.json {
        idea.pretty()
    } else {
        idea_text(&idea, id, &names)
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::chars;

    #[test]
    fn a_new_thumbnail_quotes_its_guide() {
        assert_eq!(
            make_from("A “calm” cop", true),
            "Quoted from the guide:\n“A “calm\" cop”\n\nMake it from the guide, with these reference pictures."
        );
        assert!(make_from("A cop", false).ends_with("\n\nMake it from the guide."));
        assert_eq!(
            make_from("", true),
            "Make it from these reference pictures."
        );
    }

    #[test]
    fn tables_fit_and_rows_resolve() {
        let rows = vec![
            obj! { "id" => "th-abc123", "updatedAt" => 0, "summary" => obj! { "title" => "A very long thumbnail title that goes on and on past any terminal's width for sure", "channel" => "ch-1", "run" => "running", "step" => "drawing the faces" } },
            obj! { "id" => "th-def456", "updatedAt" => 0, "summary" => obj! { "title" => "Second", "run" => "idle" } },
        ];
        let names = vec![("ch-1".to_owned(), "Female Felons".to_owned())];
        assert!(thumbs_table(&rows, &names, 80)
            .lines()
            .all(|line| chars(line) <= 80));
        assert_eq!(pick("th-def", &rows).len(), 1);
        assert_eq!(pick("second", &rows).len(), 1);
        assert_eq!(pick("th-", &rows).len(), 2);
        assert!(pick("zz", &rows).is_empty());
        let ideas = vec![
            obj! { "id" => "id-1", "updatedAt" => 0, "place" => obj! { "list" => "Approved" }, "summary" => obj! { "title" => "An idea with a long, long title that has to be cut to fit eighty columns", "status" => "new", "run" => "failed", "step" => "reading" } },
        ];
        let table = ideas_table(&ideas, &[], 80);
        assert!(table.lines().all(|line| chars(line) <= 80));
        assert!(table.contains("Approved"));
    }
}
