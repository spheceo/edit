//! `edit transcribe` and `edit words` (cli_captions.ts, #158, #188): the caption tools a person or an outside agent
//! needs without opening the editor. `transcribe` hears one stretch of a media item again through the agent's own
//! MCP tool; `words` shows the one word list captions are starred and muted from, and adds a channel's word through
//! `set_addon`. A failure exits 2; a tool's refusal is said as it is and exits 1.

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::table::{table, table_fit, Fit};
use crate::words::js_number;
use crate::{err, obj, out, Fail, Res};

const TRANSCRIBE_USAGE: &str =
    "usage: edit transcribe <project> --range <start>-<end> [--media <id|name>] [--json]";
const WORDS_USAGE: &str = "usage: edit words [--channel <name|key>] [--json] | edit words add <word> --channel <name|key> --starred|--muted [--json]";

/// `edit transcribe|words …`.
pub async fn run(client: &Client, command: &str, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(if command == "transcribe" {
            TRANSCRIBE_USAGE
        } else {
            WORDS_USAGE
        });
        return Ok(());
    }
    if command == "transcribe" {
        transcribe(client, &given).await
    } else {
        words(client, &given).await
    }
}

/// An MCP tool's text answer; its refusal said as it is (exit 1).
async fn tool_text(client: &Client, name: &str, args: J, project: &str) -> Res<String> {
    let path = format!("/mcp?project={}", encode(project));
    let answer = client.api("POST", &path, Some(&obj! { "jsonrpc" => "2.0", "id" => 1, "method" => "tools/call", "params" => obj! { "name" => name, "arguments" => args } })).await?;
    let error = answer.get("error");
    if !error.is_null() {
        return Err(Fail::new(
            error.get("message").str().unwrap_or("the tool call failed"),
        ));
    }
    let result = answer.get("result");
    let text = result
        .get("content")
        .arr()
        .iter()
        .filter(|part| part.get("type").str() == Some("text"))
        .filter_map(|part| part.get("text").str())
        .filter(|one| !one.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if result.get("isError").is_true() {
        err(&if text.is_empty() {
            format!("{name} failed")
        } else {
            text
        });
        return Err(Fail::silent(1));
    }
    Ok(text)
}

fn decimal(text: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match text.split_once('.') {
        Some((whole, fraction)) => number(whole) && number(fraction),
        None => number(text),
    }
}

/// `--range 12-34.5`, in seconds.
pub fn range_of(given: &Flags) -> Res<Option<(f64, f64)>> {
    let Some(raw) = given.get("range") else {
        return Ok(None);
    };
    let Some((start, end)) = raw
        .split_once('-')
        .filter(|(start, end)| decimal(start) && decimal(end))
    else {
        return Err(Fail::new(
            "--range is start-end in seconds, like --range 82.5-91",
        ));
    };
    let (start, end) = (js_number(start), js_number(end));
    if end <= start {
        return Err(Fail::new("--range's end must be after its start"));
    }
    Ok(Some((start, end)))
}

async fn transcribe(client: &Client, given: &Flags) -> Res<()> {
    given.check(&["range", "media"], TRANSCRIBE_USAGE)?;
    let Some(query) = given.rest.first() else {
        return Err(Fail::new(TRANSCRIBE_USAGE));
    };
    let Some((start, end)) = range_of(given)? else {
        return Err(Fail::new(format!("{TRANSCRIBE_USAGE}\nA range is required, so a bad stretch is heard again instead of the whole file.")));
    };
    let found = client.resolve_project(query).await?;
    let project = client
        .api("GET", &format!("/api/projects/{}", encode(&found.id)), None)
        .await?;
    let audible: Vec<&J> = project
        .get("project")
        .get("media")
        .arr()
        .iter()
        .filter(|one| {
            one.get("has_audio").is_true() && matches!(one.get("kind").text(), "video" | "audio")
        })
        .collect();
    let wanted = given.get("media");
    let media = match &wanted {
        None => audible.first().copied(),
        Some(wanted) => audible.iter().copied().find(|one| {
            one.get("id").str() == Some(wanted) || one.get("name").str() == Some(wanted)
        }),
    };
    let Some(media) = media else {
        return Err(Fail::new(match wanted {
            None => "this project has no audible footage to transcribe".to_owned(),
            Some(wanted) => format!("no audible media matches \"{wanted}\""),
        }));
    };
    let text = tool_text(client, "transcribe", obj! { "media_id" => media.get("id").clone(), "start" => start, "end" => end, "again" => true }, &found.id).await?;
    if given.json {
        out(&obj! { "project" => found.id.as_str(), "media" => media.get("id").clone(), "range" => J::Arr(vec![J::from(start), J::from(end)]), "result" => text }.pretty());
    } else {
        out(&text);
    }
    Ok(())
}

/// The channel `query` names: by key, title or handle exactly, else a part of only one.
async fn channel_key(client: &Client, query: &str) -> Res<String> {
    let channels = client
        .api("GET", "/api/channels", None)
        .await?
        .get("channels")
        .arr()
        .to_vec();
    let clean = |name: &str| {
        name.trim()
            .to_lowercase()
            .trim_start_matches('@')
            .to_owned()
    };
    let want = clean(query);
    let names = |one: &J| {
        [
            one.get("key").cell(),
            one.get("title").cell(),
            one.get("handle").str().unwrap_or("").to_owned(),
        ]
        .map(|name| clean(&name))
    };
    let exact: Vec<&J> = channels
        .iter()
        .filter(|one| names(one).contains(&want))
        .collect();
    let found = if exact.is_empty() {
        channels
            .iter()
            .filter(|one| names(one).iter().any(|name| name.contains(&want)))
            .collect()
    } else {
        exact
    };
    match found.as_slice() {
        [one] => Ok(one.get("key").cell()),
        [] => Err(Fail::new(format!("no channel matches \"{query}\""))),
        many => {
            let rows: Vec<J> = many.iter().map(|one| obj! { "key" => one.get("key").clone(), "name" => one.get("title").clone() }).collect();
            Err(Fail::new(format!(
                "\"{query}\" could be {} channels:\n{}",
                many.len(),
                table(&rows, &["key", "name"])
            )))
        }
    }
}

/// The word list as rows: where each word comes from, and whether it's starred and muted.
pub fn word_rows(list: &J) -> Vec<J> {
    let on = list.get("on").is_true();
    let yes = |set: bool| if set { "yes" } else { "no" };
    let row = |word: &J, place: &str, starred: bool, muted: bool| obj! { "word" => word.clone(), "where" => place, "starred" => yes(starred), "muted" => yes(muted) };
    let place = |name: &str| {
        if on {
            name.to_owned()
        } else {
            format!("{name} (off)")
        }
    };
    let mut rows: Vec<J> = list
        .get("built_in")
        .arr()
        .iter()
        .map(|word| row(word, "built in", true, true))
        .collect();
    rows.extend(
        list.get("list_additions")
            .arr()
            .iter()
            .map(|word| row(word, &place("channel list"), on, on)),
    );
    rows.extend(
        list.get("channel_additions")
            .arr()
            .iter()
            .map(|word| row(word, &place("channel"), on, on)),
    );
    rows.extend(
        list.get("starred_additions")
            .arr()
            .iter()
            .map(|word| row(word, &place("channel"), on, false)),
    );
    rows
}

async fn words(client: &Client, given: &Flags) -> Res<()> {
    let adding = given.rest.first().map(String::as_str) == Some("add");
    given.check(
        if adding {
            &["channel", "starred", "muted"]
        } else {
            &["channel"]
        },
        WORDS_USAGE,
    )?;
    let channel = match given.get("channel") {
        Some(channel) => channel,
        None => {
            let channels = client.api("GET", "/api/channels", None).await?;
            match channels.get("channels").arr() {
                [one] => one.get("key").cell(),
                _ => {
                    return Err(Fail::new(
                        "--channel is required when there isn't exactly one channel",
                    ))
                }
            }
        }
    };
    let key = channel_key(client, &channel).await?;
    let list_path = format!("/api/host/channels/{}/words", encode(&key));
    if !adding {
        let list = client.api("GET", &list_path, None).await?;
        out(&if given.json {
            list.pretty()
        } else {
            table_fit(
                &word_rows(&list),
                &["word", "where", "starred", "muted"],
                Fit::cut(&["word"]),
            )
        });
        return Ok(());
    }
    let Some(word) = given
        .rest
        .get(1)
        .map(|word| word.trim())
        .filter(|word| !word.is_empty())
    else {
        return Err(Fail::new(WORDS_USAGE));
    };
    if given.has("starred") == given.has("muted") {
        return Err(Fail::new("say --starred or --muted"));
    }
    let projects = client.api("GET", "/api/host/projects", None).await?;
    let Some(project) = projects
        .get("projects")
        .arr()
        .iter()
        .find(|one| one.get("channel").str() == Some(key.as_str()))
        .map(|one| one.get("id").cell())
    else {
        return Err(Fail::new(format!(
            "{key} has no project on this machine to set the word through"
        )));
    };
    let before = client.api("GET", &list_path, None).await?;
    let own: Vec<String> = before
        .get("channel_additions")
        .arr()
        .iter()
        .chain(before.get("starred_additions").arr())
        .map(|one| {
            one.text()
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_lowercase()
        })
        .collect();
    let raw = given.rest.get(1).cloned().unwrap_or_default();
    if own.contains(&word.to_lowercase()) {
        out(&format!("{raw} is already on {key}'s word list"));
        return Ok(());
    }
    // Each setting merges over what's there: read it, add this one, set the whole list back.
    let setting = if given.has("muted") {
        "words"
    } else {
        "starred"
    };
    let existing = if setting == "words" {
        before.get("channel_additions")
    } else {
        before.get("starred_additions")
    };
    let mut list = existing.arr().to_vec();
    list.push(J::from(word));
    let args = obj! { "name" => "muted-words", "on" => true, "settings" => J::obj([(setting, J::Arr(list))]), "reason" => format!("edit words add {raw}") };
    let text = tool_text(client, "set_addon", args, &project).await?;
    if given.json {
        out(&obj! { "channel" => key.as_str(), "word" => raw.as_str(), "result" => text }.pretty());
    } else {
        out(&text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ranges_and_lists_words() {
        let args = |text: &[&str]| {
            Flags::parse(&text.iter().map(|one| (*one).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(
            range_of(&args(&["p", "--range", "82.5-91"])).unwrap(),
            Some((82.5, 91.0))
        );
        assert!(range_of(&args(&["p", "--range", "91-82"])).is_err());
        assert!(range_of(&args(&["p", "--range", "a-b"])).is_err());
        assert_eq!(range_of(&args(&["p"])).unwrap(), None);
        let list = J::parse(r#"{"on":false,"built_in":["damn"],"list_additions":[],"channel_additions":["heck"],"starred_additions":["dang"]}"#).unwrap();
        let rows = word_rows(&list);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].get("where").text(), "channel (off)");
        assert_eq!(rows[2].get("muted").text(), "no");
    }
}
