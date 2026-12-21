//! `edit devices` and the global `--machine` selector. Resolve the destination once, by id or
//! unambiguous name, before a project command makes its first call. The local server keeps the
//! credentials and connects to that computer through its own Cloudflare Tunnel.

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::table::table;
use crate::{obj, out, say, Fail, Res};

pub fn take_machine(args: &[String]) -> Res<(Option<&str>, Vec<String>)> {
    let mut rest = Vec::new();
    let mut machine = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if crate::flags::VALUED.contains(&arg.as_str()) {
            rest.push(arg.clone());
            rest.extend(args.next().cloned());
            continue;
        }
        let value = if arg == "--machine" {
            args.next().map(String::as_str)
        } else if let Some(value) = arg.strip_prefix("--machine=") {
            Some(value)
        } else {
            rest.push(arg.clone());
            continue;
        };
        let name = value
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .ok_or_else(|| Fail::new("--machine requires a name or id (edit devices)"))?;
        if machine.replace(name).is_some() {
            return Err(Fail::new("Choose one --machine per command."));
        }
    }
    Ok((machine, rest))
}

fn edit_page(reference: &str) -> Option<reqwest::Url> {
    let reference = reference.trim();
    let url = if reference.starts_with('/') {
        reqwest::Url::parse(&format!("https://edit.spheceo.com{reference}"))
    } else {
        reqwest::Url::parse(reference)
    };
    let url = url.ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !matches!(
            url.host_str(),
            Some("edit.spheceo.com" | "edit.localhost" | "localhost" | "127.0.0.1" | "[::1]")
        )
        || !["/p/", "/scripts/", "/ideas/", "/thumbnails/"]
            .iter()
            .any(|prefix| url.path().starts_with(prefix))
    {
        return None;
    }
    Some(url)
}

pub fn linked_id(reference: &str, lane: &str) -> Option<String> {
    let url = edit_page(reference)?;
    let id = url
        .path()
        .strip_prefix(&format!("/{lane}/"))?
        .trim_end_matches('/');
    (!id.is_empty() && !id.contains('/')).then(|| crate::short_id::percent_decode(id))
}

/// Only a work reference can choose a machine. A link in an agent's message,
/// a filename or a source URL must never redirect the command.
pub fn link_machine(reference: &str) -> Res<Option<String>> {
    let Some(url) = edit_page(reference) else {
        return Ok(None);
    };
    let mut machine = None;
    for (_, value) in url.query_pairs().filter(|(key, _)| key == "machine") {
        if !valid_id(&value) || machine.is_some() {
            return Err(Fail::new("This Edit link doesn't identify one computer."));
        }
        machine = Some(value.into_owned());
    }
    Ok(machine)
}

pub fn reference_machine(command: Option<&str>, args: &[String]) -> Res<Option<String>> {
    let given = Flags::parse(args);
    let reference = match command {
        Some("new") => {
            let mut machine = None;
            for input in &given.rest {
                if linked_id(input, "scripts").is_none() {
                    continue;
                }
                if let Some(id) = link_machine(input)? {
                    if machine.as_ref().is_some_and(|other| other != &id) {
                        return Err(Fail::new("These scripts name different computers. Run edit new separately for each computer."));
                    }
                    machine = Some(id);
                }
            }
            return Ok(machine);
        }
        Some("script")
            if matches!(
                given.rest.first().map(String::as_str),
                Some(
                    "pull"
                        | "build"
                        | "revise"
                        | "proposals"
                        | "detach"
                        | "versions"
                        | "restore"
                        | "share"
                )
            ) =>
        {
            given.rest.get(1).cloned()
        }
        Some(
            "open" | "project" | "import" | "answer" | "do" | "export" | "clips" | "media"
            | "frame" | "chat" | "steer" | "pause" | "resume" | "queue" | "feedback" | "script"
            | "idea" | "thumb",
        ) => given.rest.first().cloned(),
        Some("events") => given.get("project"),
        Some("wait") => given.rest.get(1).cloned(),
        _ => None,
    };
    link_machine(reference.as_deref().unwrap_or_default())
}

fn valid_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Debug)]
pub struct Chosen {
    pub id: String,
    local: bool,
}

impl Chosen {
    pub fn remote(&self) -> Option<&str> {
        (!self.local).then_some(self.id.as_str())
    }
}

pub fn choose(directory: &J, name: &str) -> Res<Chosen> {
    let devices = directory.get("devices").arr();
    let by_id = devices
        .iter()
        .find(|row| row.get("machine").str() == Some(name));
    let row = if let Some(row) = by_id {
        row
    } else {
        let mut matches = devices
            .iter()
            .filter(|row| row.get("name").text().eq_ignore_ascii_case(name));
        let found = matches.next().ok_or_else(|| {
            Fail::new(format!(
                "No computer called {name}. Run edit devices to see your computers."
            ))
        })?;
        if matches.next().is_some() {
            return Err(Fail::new(format!(
                "Several computers are called {name}. Choose an id from edit devices."
            )));
        }
        found
    };
    let id = row.get("machine").text();
    if !valid_id(id) {
        return Err(Fail::new("Edit returned an invalid computer id."));
    }
    let local = directory.get("local").str() == Some(id);
    if !local && row.get("online").bool() == Some(false) {
        return Err(Fail::new(format!(
            "{name} is offline. Open Edit there and try again."
        )));
    }
    Ok(Chosen {
        id: id.to_owned(),
        local,
    })
}

pub async fn list(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    let usage = "usage: edit devices [--json]";
    if given.want_help() {
        out(usage);
        return Ok(());
    }
    given.check(&[], usage)?;
    if !given.rest.is_empty() {
        return Err(Fail::new(usage));
    }
    let directory = client.api("GET", "/api/devices", None).await?;
    let rows = directory.get("devices").arr().iter().map(|one| {
        let local = one.get("machine") == directory.get("local");
        let status = if local { "here" } else { match one.get("online").bool() {
            Some(true) => "online", Some(false) => "offline", None => "unknown",
        }};
        obj! { "computer" => one.get("name").cell(), "status" => status, "id" => one.get("machine").cell(), "host" => if one.get("persistent").is_true() { "on" } else { "off" }, "build" => one.get("build").cell() }
    }).collect::<Vec<_>>();
    say(
        given.json,
        &directory,
        &table(&rows, &["computer", "status", "id", "host", "build"]),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_is_unique_and_never_silently_local() {
        let data = J::parse(
            r#"{"local":"local-123","devices":[
            {"machine":"local-123","name":"Laptop","online":true},
            {"machine":"remote-12","name":"Studio","online":true},
            {"machine":"remote-34","name":"studio","online":false},
            {"machine":"../local","name":"Unsafe","online":true}
        ]}"#,
        )
        .unwrap();
        assert_eq!(choose(&data, "laptop").unwrap().remote(), None);
        assert_eq!(
            choose(&data, "remote-12").unwrap().remote(),
            Some("remote-12")
        );
        for bad in ["Studio", "remote-34", "Unsafe", "anywhere", "remote"] {
            assert!(choose(&data, bad).is_err());
        }
    }

    #[test]
    fn links_route_the_reference_only() {
        let link = "https://edit.spheceo.com/p/p1?machine=studio-123";
        assert_eq!(link_machine(link).unwrap().as_deref(), Some("studio-123"));
        assert_eq!(
            link_machine("/p/p1?frame=2&machine=mini-1234")
                .unwrap()
                .as_deref(),
            Some("mini-1234")
        );
        assert!(link_machine("/p/p1?machine=abc&machine=mini-1234").is_err());
        assert!(link_machine("/p/p1?machine=").is_err());
        assert_eq!(
            link_machine("https://elsewhere.example/p/p1?machine=studio-123").unwrap(),
            None
        );
        assert_eq!(
            reference_machine(Some("do"), &["here".into(), link.into()]).unwrap(),
            None
        );
        let script = "https://edit.spheceo.com/scripts/s42?machine=mini-12345";
        assert_eq!(linked_id(script, "scripts").as_deref(), Some("s42"));
        assert_eq!(linked_id(script, "ideas"), None);
        assert_eq!(
            reference_machine(Some("script"), &["build".into(), script.into()])
                .unwrap()
                .as_deref(),
            Some("mini-12345")
        );
        assert_eq!(
            reference_machine(Some("new"), &[script.into()])
                .unwrap()
                .as_deref(),
            Some("mini-12345")
        );
        assert!(reference_machine(
            Some("new"),
            &[script.into(), "/scripts/s43?machine=desk-67890".into()]
        )
        .is_err());
    }

    #[test]
    fn one_target_anywhere_in_the_command() {
        for args in [
            "--machine",
            "--machine=",
            "new --machine --start",
            "--machine here --machine=there jobs",
        ] {
            assert!(take_machine(&args.split(' ').map(str::to_owned).collect::<Vec<_>>()).is_err());
        }
        let args = ["do", "id", "--machine=Studio", "cut this"].map(str::to_owned);
        let (chosen, rest) = take_machine(&args).unwrap();
        assert_eq!(chosen, Some("Studio"));
        assert_eq!(rest, ["do", "id", "cut this"]);
        let title = ["new", "--name", "--machine=Studio", "--blank"].map(str::to_owned);
        assert_eq!(take_machine(&title).unwrap(), (None, title.to_vec()));
    }
}
