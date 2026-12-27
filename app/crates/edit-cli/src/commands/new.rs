//! `edit new` (cli_new.ts, #39) and starting a script (cli_script_start.ts):
//!
//!   edit new <script-url> [<url2> …] [--channel <name>] [--name "…"] [--start] [--wait] [--notify] [--hold-narration]
//!
//! Each link (a Google Doc script, Drive footage, YouTube videos: what New project takes) becomes its own project,
//! all at once: its script read (`/api/scripts/preview`), the project made on the channel (`POST /api/projects`), the
//! script attached and its import started (`/script`), a refused script leaving no empty project behind. A script
//! or its review link starts its edit from the finished script; a Trello card is script mode's first (#135). `--start`
//! gives it Home's first message once its import is in; `--wait` follows each import; `--notify` leaves a watch.

use crate::client::{is_review_link, Client};
use crate::commands::card::card_id;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::{encode, short_id};
use crate::wait::{wait_and_say, Notify, Say};
use crate::words::now_ms;
use crate::{err, obj, out, Fail, Res};

const USAGE: &str = "usage: edit new <script-url|script-link|script-id> [<url2> …] [--channel <name>] [--name \"…\"] [--start] [--wait] [--notify] [--hold-narration] [--machine <name|id>] [--json]\n       edit new --blank --name \"…\" [--channel <name>] [--machine <name|id>] [--json]";

/// The first message `--start` gives a project: Home's, word for word (Home.tsx `create`).
pub const START: &str = "Start the editing workflow.";

fn slug(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// The channel `name` names: its key, title, label or handle, whole (any case, spaces and signs aside), else a
/// unique part.
pub fn channel_named(name: &str, channels: &[J]) -> Res<J> {
    let wanted = slug(name);
    let names = |one: &J| -> Vec<String> {
        [
            one.get("key").text(),
            one.get("title").text(),
            one.get("label").text(),
            one.get("handle").text(),
        ]
        .iter()
        .map(|one| slug(one))
        .filter(|one| !one.is_empty())
        .collect()
    };
    let exact: Vec<&J> = channels
        .iter()
        .filter(|one| one.get("key").str() == Some(name) || names(one).contains(&wanted))
        .collect();
    if let [one] = exact.as_slice() {
        return Ok((*one).clone());
    }
    let part: Vec<&J> = if wanted.is_empty() {
        Vec::new()
    } else {
        channels
            .iter()
            .filter(|one| names(one).iter().any(|each| each.contains(&wanted)))
            .collect()
    };
    if let [one] = part.as_slice() {
        return Ok((*one).clone());
    }
    if part.len() > 1 {
        return Err(Fail::new(format!(
            "--channel {name} could be {}",
            part.iter()
                .map(|one| one.get("title").text())
                .collect::<Vec<_>>()
                .join(" or ")
        )));
    }
    let listed = channels
        .iter()
        .map(|one| one.get("title").text())
        .collect::<Vec<_>>()
        .join(", ");
    Err(Fail::new(format!(
        "no channel is called {name}: {}",
        if listed.is_empty() {
            "none is given to you"
        } else {
            listed.as_str()
        }
    )))
}

/// When a project was made, from its id (`p<ms>-<n>`); 0 when it doesn't say.
fn made_at(id: &str) -> f64 {
    id.strip_prefix('p')
        .and_then(|rest| rest.split_once('-'))
        .and_then(|(ms, _)| {
            (!ms.is_empty() && ms.bytes().all(|one| one.is_ascii_digit()))
                .then(|| ms.parse::<f64>().ok())
                .flatten()
        })
        .unwrap_or(0.0)
}

/// The channel a new project goes on with no --channel, and why: the one this machine's newest project with a
/// channel is on (the last used), else the only one there is. None with none to choose from.
pub fn default_channel(channels: &[J], projects: &[J]) -> Option<(J, &'static str)> {
    let mut known: Vec<&J> = projects
        .iter()
        .filter(|one| {
            one.get("channel").str().is_some_and(|key| {
                channels
                    .iter()
                    .any(|channel| channel.get("key").str() == Some(key))
            })
        })
        .collect();
    known.sort_by(|a, b| made_at(b.get("id").text()).total_cmp(&made_at(a.get("id").text())));
    if let Some(newest) = known.first() {
        let key = newest.get("channel").text();
        return channels
            .iter()
            .find(|one| one.get("key").str() == Some(key))
            .map(|one| (one.clone(), "the last one used"));
    }
    match channels {
        [only] => Some((only.clone(), "the only one")),
        _ => None,
    }
}

/// True when a footage script hasn't been written by its first build yet.
pub fn needs_first_build(script: &J) -> bool {
    script.get("builtAt").is_null()
        && !script
            .get("clips")
            .arr()
            .iter()
            .any(|clip| clip.get("kind").str() == Some("cut-in"))
}

/// Reads the Trello card `link` through the server, as the New script dialog does.
pub async fn read_trello_card(client: &Client, link: &str) -> Res<J> {
    client
        .api(
            "POST",
            "/api/script/trello/card",
            Some(&obj! { "link" => link }),
        )
        .await
}

fn trello_link(text: &str) -> bool {
    let lower = text.to_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .map(|rest| rest.strip_prefix("www.").unwrap_or(rest));
    let rest = rest.unwrap_or(&lower);
    (rest.starts_with("trello.com/") || rest.starts_with("kanban.spheceo.com/"))
        && card_id(rest).is_some()
}

fn drive_link(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .map(|rest| rest.strip_prefix("www.").unwrap_or(rest))
        .is_some_and(|rest| rest.starts_with("drive.google.com/"))
}

/// How a script is started.
#[derive(Default)]
pub struct Start<'a> {
    pub channel: String,
    pub one_case: bool,
    pub title: Option<&'a str>,
    pub note: Option<&'a str>,
    /// false: no first build (`build: false`); a script made here builds by default.
    pub no_build: bool,
    pub card: Option<J>,
}

/// Starts one script from `inputs` (each a YouTube, Drive or Trello-card link): the created script and its card.
pub async fn start_script(
    client: &Client,
    inputs: &[String],
    options: Start<'_>,
) -> Res<(J, Option<J>)> {
    let mut card: Option<J> = None;
    let mut lines: Vec<String> = Vec::new();
    for input in inputs {
        if !trello_link(input) {
            lines.push(input.clone());
            continue;
        }
        if card.is_some() {
            return Err(Fail::new("One Trello card at a time."));
        }
        let read = match &options.card {
            Some(given) => given.clone(),
            None => read_trello_card(client, input).await?,
        };
        lines.extend(read.get("lines").arr().iter().map(J::cell));
        card = Some(read);
    }
    let usable: Vec<String> = lines
        .iter()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    if usable.is_empty() {
        return Err(Fail::new("No YouTube or Drive links found."));
    }
    let mut title = options
        .title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            card.as_ref()
                .map(|card| card.get("name").cell())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_default();
    let mut common =
        obj! { "title" => title.as_str(), "channel" => options.channel.as_str(), "person" => true };
    if !options.no_build {
        common.set("build", J::from(options.note.unwrap_or("")));
    }
    if let Some(card) = &card {
        common.set("trello", card.get("url").clone());
    }
    // The cases the card numbers without a link, kept so the script knows it's missing them: one link beside them is a
    // compilation still.
    let unlinked: Vec<J> = card
        .as_ref()
        .filter(|_| !options.one_case)
        .map(|card| card.get("unlinked").arr().to_vec())
        .unwrap_or_default();
    let script = match usable.as_slice() {
        [url] if !url.starts_with("REUSE ") && unlinked.is_empty() => {
            let kind = if drive_link(url) { "drive" } else { "youtube" };
            client
                .api(
                    "POST",
                    &format!("/api/script/scripts/{kind}"),
                    Some(&common.spread(&obj! { "url" => url.as_str() })),
                )
                .await?
        }
        _ => {
            if title.is_empty() {
                // As New script does: the first video's own title when none was given (a best effort).
                let checked = client
                    .api(
                        "POST",
                        "/api/script/videos/check",
                        Some(&obj! { "lines" => J::Arr(usable.iter().map(J::from).collect()) }),
                    )
                    .await
                    .unwrap_or(J::Arr(Vec::new()));
                title = checked
                    .arr()
                    .iter()
                    .find(|one| {
                        !one.get("reuse").is_true()
                            && one
                                .get("title")
                                .str()
                                .is_some_and(|title| !title.is_empty())
                    })
                    .map_or_else(|| "Compilation".to_owned(), |one| one.get("title").cell());
            }
            let body = common.spread(&obj! { "title" => title.as_str(), "urls" => J::Arr(usable.iter().map(J::from).collect()), "case" => options.one_case, "unlinked" => J::Arr(unlinked) });
            client
                .api("POST", "/api/script/scripts/compilation", Some(&body))
                .await?
        }
    };
    Ok((script, card))
}

/// The channel a Trello card says it's for, when none was named.
pub fn channel_from_card(card: Option<&J>) -> Option<String> {
    card.and_then(|card| card.get("channel").str())
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
}

/// Whether `reference` could be a script review link or id (not a Doc, Trello, Drive, or YouTube URL).
fn may_be_script_ref(reference: &str) -> bool {
    let trimmed = reference.trim();
    if is_review_link(trimmed) || super::devices::linked_id(trimmed, "scripts").is_some() {
        return true;
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return false;
    }
    trimmed.chars().count() >= 3
}

/// What one link became.
struct Made {
    url: String,
    id: String,
    short: String,
    name: String,
    channel: Option<String>,
    started: bool,
    script: Option<String>,
}

impl Made {
    fn link(&self, client: &Client) -> Option<String> {
        client.work_link(
            if self.script.is_some() {
                "scripts"
            } else {
                "p"
            },
            &self.id,
        )
    }

    fn line(&self, client: &Client) -> String {
        let mut line = format!("{}  {}  {}", self.id, self.short, self.name);
        if self.script.is_some() {
            line.push_str("  script started; its edit is made once the script is written");
        }
        if let Some(link) = self.link(client) {
            line.push_str(&format!("  {link}"));
        }
        line
    }

    fn json(&self, client: &Client) -> J {
        let mut value = obj! { "url" => self.url.as_str(), "id" => self.id.as_str(), "short" => self.short.as_str(), "name" => self.name.as_str(), "channel" => self.channel.clone(), "started" => self.started };
        if let Some(script) = &self.script {
            value.set("script", J::from(script.as_str()));
        }
        if let Some(link) = self.link(client) {
            value.set("link", J::from(link));
        }
        value
    }
}

/// How each link is made.
struct How<'a> {
    name: Option<&'a str>,
    channel: Option<&'a J>,
    explicit: bool,
    start: bool,
    channels: &'a [J],
    hold: bool,
}

async fn first_steps(client: &Client, project: &str, how: &How<'_>) -> Res<()> {
    if how.hold {
        client
            .api(
                "POST",
                &format!("/api/projects/{}/narration-hold", encode(project)),
                Some(&obj! { "hold" => true }),
            )
            .await?;
    }
    if how.start {
        client
            .api(
                "POST",
                &format!("/api/projects/{}/first-prompt", encode(project)),
                Some(&obj! { "text" => START }),
            )
            .await?;
    }
    Ok(())
}

fn handoff_body(how: &How<'_>) -> J {
    match (how.explicit, how.channel) {
        (true, Some(channel)) => obj! { "channel" => channel.get("key").clone() },
        _ => obj! {},
    }
}

/// One link or script made into a project, its import started (and its first message given, with `start`).
async fn make(client: &Client, url: &str, how: &How<'_>) -> Res<Made> {
    let name = how.name.map(str::trim).filter(|name| !name.is_empty());
    let channel_title = |fallback: Option<String>| {
        if how.explicit {
            how.channel.map(|channel| channel.get("title").cell())
        } else {
            fallback
        }
    };
    if may_be_script_ref(url) {
        let resolved = client.resolve_script(url).await;
        // A link to Edit is unambiguous. Don't fall through to importing it as a Google Doc.
        let found = if super::devices::linked_id(url, "scripts").is_some() {
            Some(resolved?)
        } else {
            resolved.ok()
        };
        if let Some(found) = found {
            let status = found.get("status").text();
            if status != "ready" {
                let why = match status {
                    "writing" => "Its script is still being written".to_owned(),
                    "failed" => "its build failed".to_owned(),
                    "unwritten" => "it isn't written yet".to_owned(),
                    other => format!("its import is {other}"),
                };
                return Err(Fail::new(format!(
                    "{} can't start an edit: {why}.",
                    found.get("title").text()
                )));
            }
            let imported = client
                .api(
                    "POST",
                    &format!(
                        "/api/script/handoff/{}/import",
                        encode(found.get("id").text())
                    ),
                    Some(&handoff_body(how)),
                )
                .await?;
            let project = imported.get("project").text().to_owned();
            first_steps(client, &project, how).await?;
            return Ok(Made {
                url: url.to_owned(),
                short: short_id(&project),
                name: name.map_or_else(|| found.get("title").cell(), str::to_owned),
                channel: channel_title(found.get("channel").str().map(str::to_owned)),
                started: how.start,
                script: None,
                id: project,
            });
        }
    }
    if card_id(url).is_some() {
        let card = read_trello_card(client, url).await?;
        let listed = client.api("GET", "/api/host/scripts", None).await?;
        let scripts = listed.get("scripts").arr();
        let existing = scripts
            .iter()
            .find(|one| {
                one.get("trello").str() == card.get("url").str() && !card.get("url").is_null()
            })
            .or_else(|| {
                if card.get("scripted").is_true() {
                    scripts
                        .iter()
                        .find(|one| one.get("title").str() == card.get("name").str())
                } else {
                    None
                }
            });
        let card_channel = card.get("channel").str().map(str::to_owned);
        let mut auto = obj! { "start" => how.start };
        if how.start {
            auto.set("prompt", J::from(START));
        }
        auto.set("card", card.get("url").clone());
        if how.hold {
            auto.set("hold", J::Bool(true));
        }
        if let Some(existing) = existing {
            let id = existing.get("id").text().to_owned();
            // A script already made from the card is the one script mode finishes; an unwritten one is never laid out as a mute edit (#135).
            let detail = client
                .api("GET", &format!("/api/script/scripts/{}", encode(&id)), None)
                .await?;
            let footage = detail
                .get("importStatus")
                .str()
                .or_else(|| detail.get("status").str())
                .map(str::to_owned);
            if needs_first_build(&detail) {
                if footage.as_deref() != Some("ready") && !detail.has("firstBuild") {
                    return Err(Fail::new(format!("{}: its script isn't written yet. Finish its import, then: edit script build {}", existing.get("title").text(), short_id(&id))));
                }
                if footage.as_deref() == Some("ready")
                    && !detail.has("firstBuild")
                    && !existing.get("building").is_true()
                {
                    client
                        .api(
                            "POST",
                            &format!("/api/script/scripts/{}/build", encode(&id)),
                            Some(&obj! { "note" => "", "review" => true }),
                        )
                        .await?;
                }
                client
                    .api(
                        "POST",
                        &format!("/api/script/scripts/{}/auto-edit", encode(&id)),
                        Some(&auto),
                    )
                    .await?;
                return Ok(Made {
                    url: url.to_owned(),
                    short: short_id(&id),
                    name: existing.get("title").cell(),
                    channel: channel_title(card_channel),
                    started: how.start,
                    script: Some(id.clone()),
                    id,
                });
            }
            let imported = client
                .api(
                    "POST",
                    &format!("/api/script/handoff/{}/import", encode(&id)),
                    Some(&handoff_body(how)),
                )
                .await?;
            let project = imported.get("project").text().to_owned();
            first_steps(client, &project, how).await?;
            return Ok(Made {
                url: url.to_owned(),
                short: short_id(&project),
                name: name.map_or_else(|| existing.get("title").cell(), str::to_owned),
                channel: channel_title(card_channel),
                started: how.start,
                script: None,
                id: project,
            });
        }
        let key = if how.explicit {
            how.channel.map(|channel| channel.get("key").cell())
        } else {
            card_channel
                .clone()
                .or_else(|| how.channel.map(|channel| channel.get("key").cell()))
        };
        let Some(key) = key else {
            return Err(Fail::new("say which channel with --channel"));
        };
        if how.explicit {
            let remember = obj! { "board" => card.get("board").clone(), "boardName" => card.get("boardName").clone(), "list" => card.get("list").clone(), "listName" => card.get("listName").clone(), "channel" => key.as_str() };
            let _ = client
                .api("POST", "/api/script/trello/remember", Some(&remember))
                .await;
        }
        let one_case = how
            .channels
            .iter()
            .find(|one| one.get("key").str() == Some(key.as_str()))
            .is_some_and(|one| one.get("compilation").bool() == Some(false));
        let (script, _) = start_script(
            client,
            &[url.to_owned()],
            Start {
                channel: key.clone(),
                one_case,
                title: how.name,
                note: None,
                no_build: false,
                card: Some(card),
            },
        )
        .await?;
        let id = script.get("id").text().to_owned();
        client
            .api(
                "POST",
                &format!("/api/script/scripts/{}/auto-edit", encode(&id)),
                Some(&auto),
            )
            .await?;
        let title = how
            .channels
            .iter()
            .find(|one| one.get("key").str() == Some(key.as_str()))
            .map_or(key.clone(), |one| one.get("title").cell());
        return Ok(Made {
            url: url.to_owned(),
            short: short_id(&id),
            name: script.get("title").cell(),
            channel: Some(title),
            started: how.start,
            script: Some(id.clone()),
            id,
        });
    }
    let preview = client
        .api("POST", "/api/scripts/preview", Some(&obj! { "url" => url }))
        .await?;
    let title = name
        .map(str::to_owned)
        .or_else(|| {
            preview
                .get("title")
                .str()
                .map(|title| title.trim().to_owned())
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "Untitled".to_owned());
    let mut body = obj! { "name" => title.as_str() };
    match how.channel {
        Some(channel) => body.set("channel", channel.get("key").clone()),
        None => {
            if let Some(style) = preview.get("style").str() {
                body.set("style", J::from(style));
            }
        }
    }
    // The team's own project, as Home's New project makes one (not a hidden test project).
    body.set("person", J::Bool(true));
    let made = client.api("POST", "/api/projects", Some(&body)).await?;
    let project = made.get("project");
    let id = project.get("id").text().to_owned();
    let attach = async {
        if how.hold {
            client
                .api(
                    "POST",
                    &format!("/api/projects/{}/narration-hold", encode(&id)),
                    Some(&obj! { "hold" => true }),
                )
                .await?;
        }
        client
            .api(
                "POST",
                &format!("/api/projects/{}/script", encode(&id)),
                Some(&obj! { "url" => url }),
            )
            .await
    };
    if let Err(error) = attach.await {
        // A remote import may have started even if its reply didn't arrive.
        if !client.remote() || error.status.is_some_and(|code| (400..500).contains(&code)) {
            let _ = client
                .api("DELETE", &format!("/api/projects/{}", encode(&id)), None)
                .await;
        }
        return Err(error);
    }
    if how.start {
        client
            .api(
                "POST",
                &format!("/api/projects/{}/first-prompt", encode(&id)),
                Some(&obj! { "text" => START }),
            )
            .await?;
    }
    Ok(Made {
        url: url.to_owned(),
        short: short_id(&id),
        name: project.get("name").cell(),
        channel: how.channel.map(|channel| channel.get("title").cell()),
        started: how.start,
        script: None,
        id,
    })
}

/// `edit new …`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(USAGE);
        return Ok(());
    }
    given.check(
        &[
            "channel",
            "blank",
            "name",
            "start",
            "wait",
            "notify",
            "hold-narration",
        ],
        USAGE,
    )?;
    let urls: Vec<String> = given
        .rest
        .iter()
        .filter(|one| !one.trim().is_empty())
        .cloned()
        .collect();
    let blank = given.has("blank");
    let name = given.get("name");
    if blank {
        given.check(&["blank", "name", "channel"], USAGE)?;
        if !urls.is_empty() || name.as_deref().is_none_or(|name| name.trim().is_empty()) {
            return Err(Fail::new(USAGE));
        }
    } else if urls.is_empty() {
        return Err(Fail::new(USAGE));
    }
    if name.is_some() && urls.len() > 1 {
        return Err(Fail::new("--name names one project: give it with one link (each of several is named from its script)"));
    }
    let channels = client
        .api("GET", "/api/channels", None)
        .await?
        .get("channels")
        .arr()
        .to_vec();
    let asked = given.get("channel");
    let mut channel: Option<J> = None;
    if !channels.is_empty() {
        if let Some(asked) = &asked {
            channel = Some(channel_named(asked, &channels)?);
        } else {
            let listed = client.api("GET", "/api/host/projects", None).await?;
            let picked = default_channel(&channels, listed.get("projects").arr());
            let needs = blank
                || urls
                    .iter()
                    .any(|url| !may_be_script_ref(url) && card_id(url).is_none());
            if picked.is_none() && needs {
                return Err(Fail::new(format!(
                    "say which channel with --channel: {}",
                    channels
                        .iter()
                        .map(|one| one.get("title").text())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            if let Some((one, why)) = picked {
                if !given.json && needs {
                    err(&format!("edit: on {} ({why}; a Trello card's own channel wins, and --channel picks another)", one.get("title").text()));
                }
                channel = Some(one);
            }
        }
    } else if asked.is_some() {
        return Err(Fail::new(
            "no channel is given to you here (or channels are off): leave --channel out",
        ));
    }
    if blank {
        let title = name.as_deref().unwrap_or_default().trim();
        let mut body = obj! { "name" => title, "person" => true };
        if let Some(one) = &channel {
            body.set("channel", one.get("key").clone());
        }
        let answer = client.api("POST", "/api/projects", Some(&body)).await?;
        let id = answer.get("project").get("id").text().to_owned();
        let made = Made {
            url: String::new(),
            short: short_id(&id),
            id,
            name: title.to_owned(),
            channel: channel.map(|one| one.get("title").cell()),
            started: false,
            script: None,
        };
        crate::say(
            given.json,
            &obj! { "made" => J::Arr(vec![made.json(client)]), "failed" => J::Arr(vec![]) },
            &made.line(client),
        );
        return Ok(());
    }
    let start = given.has("start");
    let how = How {
        name: name.as_deref(),
        channel: channel.as_ref(),
        explicit: asked.is_some(),
        start,
        channels: &channels,
        hold: given.has("hold-narration"),
    };
    let mut made: Vec<Made> = Vec::new();
    let mut failed: Vec<J> = Vec::new();
    // All at once: each link's line as it's made.
    let json = given.json;
    let results = futures_util::future::join_all(urls.iter().map(|url| {
        let how = &how;
        async move {
            let result = make(client, url, how).await;
            if !json {
                match &result {
                    Ok(one) => out(&one.line(client)),
                    Err(error) => err(&format!("edit: {url}: {}", error.message)),
                }
            }
            (url.clone(), result)
        }
    }))
    .await;
    for (url, result) in results {
        match result {
            Ok(one) => made.push(one),
            Err(error) => failed.push(obj! { "url" => url, "error" => error.message }),
        }
    }
    if json {
        out(&obj! { "made" => J::Arr(made.iter().map(|one| one.json(client)).collect()), "failed" => J::Arr(failed.clone()) }.pretty());
    }
    let mut code = if failed.is_empty() { 0 } else { 1 };
    let notify = given.has("notify");
    if given.has("wait") {
        // Each import to its end, side by side (`edit wait import`): in, or what it asks (edit answer).
        let waits = made.iter().map(|one| async move {
            let query = match &one.script {
                None => vec![
                    ("what".to_owned(), "import".to_owned()),
                    ("project".to_owned(), one.id.clone()),
                ],
                Some(script) => vec![
                    ("what".to_owned(), "script".to_owned()),
                    ("script".to_owned(), script.clone()),
                ],
            };
            wait_and_say(
                client,
                &query,
                Say {
                    name: Some(&one.name),
                    timeout: None,
                    notify: if notify { Notify::Yes } else { Notify::No },
                    then: None,
                    json,
                },
            )
            .await
        });
        let codes = futures_util::future::join_all(waits).await;
        code = codes.into_iter().fold(code, i32::max);
    } else if notify {
        // The server waits (a watch) and tells the desktop when each is in or asks something; the shell goes on.
        for one in &made {
            let since = now_ms().floor();
            let body = match &one.script {
                None => {
                    obj! { "what" => "import", "project" => one.id.as_str(), "since" => since, "notify" => true }
                }
                Some(script) => {
                    obj! { "what" => "script", "script" => script.as_str(), "since" => since, "notify" => true }
                }
            };
            client.api("POST", "/api/watches", Some(&body)).await?;
        }
        if !json && !made.is_empty() {
            let one = made.len() == 1;
            if made.iter().all(|one| one.script.is_some()) {
                err(&format!(
                    "edit: the desktop is told when {} written or asks something (edit watches)",
                    if one { "it is" } else { "each is" }
                ));
            } else {
                err(&format!(
                    "edit: the desktop is told when {} in or asks something (edit watches)",
                    if one {
                        "its import is"
                    } else {
                        "each import is"
                    }
                ));
            }
        }
    } else if !json && !made.is_empty() {
        if made.iter().all(|one| one.script.is_some()) {
            err("edit: writing the script; its edit is made once it's written");
        } else {
            err(&format!(
                "edit: importing{}; edit project <id> says how it's going",
                if start {
                    ", then the first edit starts by itself"
                } else {
                    ""
                }
            ));
        }
    }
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
    fn names_a_channel_by_title_label_handle_or_part() {
        let channels = vec![
            obj! { "key" => "ch-1", "title" => "Sam's Compilations", "handle" => "@samcomps" },
            obj! { "key" => "ch-2", "title" => "Female Felons" },
        ];
        assert_eq!(
            channel_named("sams compilations", &channels)
                .unwrap()
                .get("key")
                .text(),
            "ch-1"
        );
        assert_eq!(
            channel_named("@samcomps", &channels)
                .unwrap()
                .get("key")
                .text(),
            "ch-1"
        );
        assert_eq!(
            channel_named("felon", &channels).unwrap().get("key").text(),
            "ch-2"
        );
        assert_eq!(
            channel_named("ch-2", &channels).unwrap().get("key").text(),
            "ch-2"
        );
        assert_eq!(
            channel_named("zzz", &channels).unwrap_err().message,
            "no channel is called zzz: Sam's Compilations, Female Felons"
        );
        let projects = vec![
            obj! { "id" => "p100-1", "channel" => "ch-1" },
            obj! { "id" => "p200-1", "channel" => "ch-2" },
        ];
        assert_eq!(
            default_channel(&channels, &projects)
                .unwrap()
                .0
                .get("key")
                .text(),
            "ch-2"
        );
        assert!(needs_first_build(
            &obj! { "clips" => J::Arr(vec![obj! { "kind" => "clip" }]) }
        ));
    }
}
