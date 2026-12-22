//! The commands that ask Edit to make something of a project (cli.ts):
//!
//!   edit export <id> [--review [--into <review>]] [--wait[=review|full]] [--json]
//!   edit do <id> "<instruction>" [--image <file>]… [--model <name>] [--effort <level>] [--wait] [--hold-narration]
//!                                         a picture given goes with the message, as one attached in Edit's chat (#206)
//!   edit report "<what's wrong>" ["<what happened>"] [--project <id>] [--json]
//!   edit render <id|link> [--effect <name>] [--force] [--wait] [--timeout 2h] [--notify] [--json]

use std::path::PathBuf;

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::wait::{self, timeout_of, wait_and_say, Notify, Say};
use crate::{err, obj, out, say, Fail, Res};

/// What `edit do --image` takes.
const PICTURES: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "heic"];

/// Follows what was started to its end, as `edit wait` does (its exit code as the command's).
async fn follow(client: &Client, what: &str, id: &str, json: bool) -> Res<()> {
    let mut args = vec![what.to_owned(), id.to_owned()];
    if json {
        args.push("--json".to_owned());
    }
    wait::run(client, "wait", &args).await
}

/// A problem with Edit itself, filed on its public GitHub: this computer's diagnostics go to the team alone.
pub async fn report(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    const USAGE: &str =
        "edit report \"<what's wrong>\" [\"<what happened, and what should have>\"] [--project <id>] [--json]";
    if given.want_help() {
        out(&format!("usage: {USAGE}\nThe report is public: give the project's id, never a video's or person's name."));
        return Ok(());
    }
    let Some(title) = given.rest.first().filter(|one| !one.trim().is_empty()) else {
        return Err(Fail::new(format!("Usage: {USAGE}")));
    };
    let what = given
        .rest
        .iter()
        .skip(1)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let mut body = obj! { "title" => title.as_str(), "what" => what.as_str() };
    if let Some(project) = given.get("project") {
        let found = client.resolve_project(&project).await?;
        body.set("work", J::from(format!("edit:{}", found.id).as_str()));
    }
    let res = client.api("POST", "/api/report", Some(&body)).await?;
    let words = if res.get("added_to_existing").is_true() {
        format!("Added to the open report: {}", res.get("issue").text())
    } else {
        format!("Reported: {}", res.get("issue").text())
    };
    say(given.json, &res, &words);
    Ok(())
}

pub async fn export(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out("usage: edit export <project> [--review] [--into <id>] [--wait] [--json]");
        return Ok(());
    }
    let Some(id) = given.rest.first() else {
        return Err(Fail::new(
            "Usage: edit export <project> [--review] [--wait]",
        ));
    };
    let found = client.resolve_project(id).await?;
    let path = encode(&found.id);
    if given.has("review") {
        let body = match given.get("into") {
            Some(into) if !into.is_empty() => obj! { "into" => into },
            _ => obj! {},
        };
        let res = client
            .api("POST", &format!("/api/projects/{path}/share"), Some(&body))
            .await?;
        let words = res.get("url").str().map_or_else(
            || format!("Sharing {} ({}) for review.", found.name, found.short),
            str::to_owned,
        );
        say(given.json, &res, &words);
        if given.has("wait") {
            let mode = if given.get("wait").as_deref() == Some("full") {
                "full"
            } else {
                "review"
            };
            return follow(client, mode, &found.id, given.json).await;
        }
        return Ok(());
    }
    let res = client
        .api(
            "POST",
            &format!("/api/projects/{path}/export"),
            Some(&obj! {}),
        )
        .await?;
    let words = res.get("path").str().map_or_else(
        || format!("Exporting {} ({}).", found.name, found.short),
        str::to_owned,
    );
    say(given.json, &res, &words);
    if given.has("wait") {
        return follow(client, "export", &found.id, given.json).await;
    }
    Ok(())
}

/// Reads all of stdin (`edit do <id> -`).
fn stdin_text() -> Res<String> {
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
        .map_err(|error| Fail::new(format!("stdin: {error}")))?;
    Ok(text)
}

/// The pictures `--image` names, each a file here: refused before anything is sent.
fn pictures_of(given: &Flags) -> Res<Vec<PathBuf>> {
    let named = given.all("image");
    if named.is_empty() && given.has("image") {
        return Err(Fail::new("--image needs a picture file"));
    }
    named
        .iter()
        .map(|one| {
            let path = PathBuf::from(one);
            let picture = path
                .extension()
                .and_then(|kind| kind.to_str())
                .is_some_and(|kind| PICTURES.contains(&kind.to_lowercase().as_str()));
            if !path.is_file() {
                Err(Fail::new(format!("{one}: no such file")))
            } else if picture {
                Ok(path)
            } else {
                Err(Fail::new(format!(
                    "{one}: --image takes a picture ({})",
                    PICTURES.join(", ")
                )))
            }
        })
        .collect()
}

/// The pictures put in the project, as the message names them.
async fn attach(client: &Client, project: &str, pictures: &[PathBuf]) -> Res<Vec<J>> {
    let mut out = Vec::new();
    for path in pictures {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let answer = super::transfer::upload(client, project, path, false).await?;
        let media = answer
            .get("added")
            .arr()
            .first()
            .and_then(J::str)
            .ok_or_else(|| Fail::new(format!("{name}: Edit couldn't read it as a picture")))?;
        out.push(obj! { "name" => name, "kind" => "image", "media" => media });
    }
    Ok(out)
}

pub async fn do_turn(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out("usage: edit do <project> <instruction> [--image <file>]… [--model <name>] [--effort <level>] [--wait] [--json]");
        return Ok(());
    }
    let id = given.rest.first();
    let said = given.rest.get(1..).unwrap_or(&[]).join(" ");
    let Some(id) = id.filter(|_| !said.is_empty()) else {
        return Err(Fail::new(
            "Usage: edit do <project> <instruction> [--image <file>]… [--model <name>] [--effort <level>] [--wait]",
        ));
    };
    let pictures = pictures_of(&given)?;
    let found = client.resolve_project(id).await?;
    let prompt = if said == "-" {
        stdin_text()?
    } else if given.rest.len() == 2 && said.starts_with('@') {
        let file = said.get(1..).unwrap_or("");
        std::fs::read_to_string(file).map_err(|error| Fail::new(format!("{file}: {error}")))?
    } else {
        said
    };
    let path = encode(&found.id);
    let attached = attach(client, &format!("/api/projects/{path}"), &pictures).await?;
    if given.has("hold-narration") {
        client
            .api(
                "POST",
                &format!("/api/projects/{path}/narration-hold"),
                Some(&obj! { "hold" => true }),
            )
            .await?;
    }
    // Its own id (#195): `--wait` follows this message's turn, never the one already running when it was sent (a
    // queued message's wait used to end on that earlier turn, or say no turn had started).
    let send_id = crate::commands::agents::random_uuid();
    // The route's fields are strings (routes/agent.rs `send`).
    let mut turn = obj! { "text" => prompt, "send_id" => send_id.as_str() };
    if let Some(model) = given.get("model") {
        turn.set("model", J::from(model));
    }
    if let Some(effort) = given.get("effort") {
        turn.set("effort", J::from(effort));
    }
    if !attached.is_empty() {
        // A JSON list in a string, as the page sends it (agent/chat.rs `read_attached`).
        turn.set("attachments", J::from(J::Arr(attached).compact()));
    }
    let res = client
        .api("POST", &format!("/api/projects/{path}/agent"), Some(&turn))
        .await?;
    say(
        given.json,
        &res,
        &started_words(&found.name, &found.short, &res),
    );
    if given.has("wait") {
        let code = wait_and_say(
            client,
            &turn_query(&found.id, &send_id, crate::words::now_ms()),
            Say {
                name: Some(&found.name),
                timeout: None,
                notify: Notify::No,
                then: None,
                json: false,
            },
        )
        .await;
        return if code == 0 {
            Ok(())
        } else {
            Err(Fail::silent(code))
        };
    }
    Ok(())
}

/// What `edit do` says once its message is taken: its turn started, or queued behind the one running.
pub fn started_words(name: &str, short: &str, answer: &J) -> String {
    if answer.get("queued").is_null() {
        format!("Started agent turn on {name} ({short}).")
    } else {
        format!("Queued for {name}'s agent ({short}): it starts once the turn running now ends.")
    }
}

/// The wait `edit do --wait` makes: the agent's turn of the message sent with `send_id`, whenever it starts.
pub fn turn_query(project: &str, send_id: &str, since: f64) -> wait::Query {
    vec![
        ("what".to_owned(), "agent".to_owned()),
        ("project".to_owned(), project.to_owned()),
        ("send".to_owned(), send_id.to_owned()),
        ("since".to_owned(), J::number_text(since.floor())),
    ]
}

const RENDER_USAGE: &str = "usage: edit render <project|link> [--effect <name>] [--force] [--wait] [--timeout 2h] [--notify] [--json]";

/// Starts (or re-queues) unrendered timeline effects for a project (#53).
pub async fn render(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(RENDER_USAGE);
        return Ok(());
    }
    given.check(
        &["effect", "force", "wait", "timeout", "notify"],
        RENDER_USAGE,
    )?;
    let [query] = given.rest.as_slice() else {
        return Err(Fail::new(RENDER_USAGE));
    };
    let effect = given.get("effect");
    let timeout = timeout_of(given.get("timeout").as_deref())?;
    let found = client.resolve_project(query).await?;
    let mut body = obj! {};
    if let Some(effect) = &effect {
        body.set("name", J::from(effect.as_str()));
    }
    // --force: drawn again from its code here even when its render is current (#87: one that came out empty).
    if given.has("force") {
        body.set("force", J::Bool(true));
    }
    let done = client
        .api(
            "POST",
            &format!("/api/projects/{}/effects/render", encode(&found.id)),
            Some(&body),
        )
        .await?;
    // Fonts an effect names that Edit couldn't fetch (#107): drawn in a stand-in, so said whatever else is.
    let fonts = done
        .get("fonts_missing")
        .arr()
        .iter()
        .map(|one| {
            let names = one.get("fonts").arr().iter().map(J::cell).collect::<Vec<_>>().join(", ");
            format!("{} names fonts it hasn't, drawn in a stand-in: {names} (not on Google Fonts by that name: fetch_font the closest, or use one of Edit's faces)", one.get("name").text())
        })
        .collect::<Vec<_>>()
        .join("\n");
    let placement = if done.get("placed_here").bool() == Some(false) {
        format!(
            "{} ({}): {}",
            found.name,
            found.short,
            done.get("placement").text()
        )
    } else {
        String::new()
    };
    if !given.has("wait") {
        let list = |key: &str| done.get(key).arr().iter().map(J::cell).collect::<Vec<_>>();
        let (started, rendering, fresh) = (list("started"), list("rendering"), list("fresh"));
        let failed = done.get("failed").arr();
        let mut parts = Vec::new();
        if !started.is_empty() {
            parts.push(format!(
                "started {} ({})",
                started.len(),
                started.join(", ")
            ));
        }
        if !rendering.is_empty() {
            parts.push(format!("{} already rendering", rendering.len()));
        }
        if !failed.is_empty() {
            parts.push(format!(
                "{} failed ({})",
                failed.len(),
                failed
                    .iter()
                    .map(|one| format!("{}: {}", one.get("name").text(), one.get("state").text()))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if parts.is_empty() {
            parts.push(if fresh.is_empty() {
                "no effects on the timeline to render".to_owned()
            } else {
                format!("all {} effects already rendered", fresh.len())
            });
        }
        let mut words = format!("{} ({}): {}", found.name, found.short, parts.join("; "));
        for extra in [&fonts, &placement] {
            if !extra.is_empty() {
                words.push('\n');
                words.push_str(extra);
            }
        }
        say(
            given.json,
            &obj! { "project" => found.id.as_str() }.spread(&done),
            &words,
        );
        return Ok(());
    }
    if !fonts.is_empty() && !given.json {
        out(&fonts);
    }
    if !placement.is_empty() {
        err(&format!("edit: {placement}"));
    }
    let mut query = vec![
        ("what".to_owned(), "render".to_owned()),
        ("project".to_owned(), found.id.clone()),
    ];
    if let Some(effect) = effect {
        query.push(("effect".to_owned(), effect));
    }
    let notify = if given.has("notify") {
        Notify::Yes
    } else {
        Notify::No
    };
    let code = wait_and_say(
        client,
        &query,
        Say {
            name: Some(&found.name),
            timeout,
            notify,
            then: None,
            json: given.json,
        },
    )
    .await;
    if code == 0 {
        Ok(())
    } else {
        Err(Fail::silent(code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_do_waits_on_its_own_message() {
        let query = turn_query(
            "p1",
            "6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50",
            1_765_800_000_123.7,
        );
        assert_eq!(
            query,
            vec![
                ("what".to_owned(), "agent".to_owned()),
                ("project".to_owned(), "p1".to_owned()),
                (
                    "send".to_owned(),
                    "6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e50".to_owned()
                ),
                ("since".to_owned(), "1765800000123".to_owned()),
            ]
        );
        let started = J::parse(r#"{"ok":true}"#).unwrap();
        assert_eq!(
            started_words("Six Cases", "kx7jh", &started),
            "Started agent turn on Six Cases (kx7jh)."
        );
        let queued = J::parse(r#"{"ok":true,"queued":{"id":"queued-1","text":"x"}}"#).unwrap();
        assert_eq!(
            started_words("Six Cases", "kx7jh", &queued),
            "Queued for Six Cases's agent (kx7jh): it starts once the turn running now ends."
        );
    }
}
