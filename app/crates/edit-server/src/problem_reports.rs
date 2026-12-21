//! Problem reports (problem_reports.ts): each computer's own (its log, what needs attention, how long things took),
//! sent to the team's cloud so an admin pulls them on theirs. They go by themselves (there's no Report button). Kept
//! under `edit/reports/<day>/` on R2: anyone signed in sends, only an admin reads or lists (the relay holds that line).
//! A copy stays on the sender's computer too (`<home>/reports-sent`). Each computer's latest is kept up to date under
//! `edit/reports/latest/<slug>.txt` (remote_actions.rs `keep_latest`).
//!
//!   GET /api/reports?days=7   the team's reports of the last days, newest first (admins)
//!   GET /api/reports/latest   every computer's latest report (admins)

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::config::current_build;
use crate::files::now_ms;
use crate::jobs::iso;
use crate::{diag, App};

const PREFIX: &str = "edit/reports/";
const LATEST: &str = "edit/reports/latest/";
/// Reports are text; anything longer is cut (a runaway log).
const MAX_BYTES: usize = 2_000_000;
pub const ADMINS_ONLY: &str = "Only an admin can read the team's problem reports.";

fn day(ms: u64) -> String {
    iso(ms).chars().take(10).collect()
}

/// A computer's name as its reports are kept under: `JJ's MacBook Pro` is `jj-s-macbook-pro`.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for char in text.to_lowercase().chars() {
        if char.is_ascii_lowercase() || char.is_ascii_digit() {
            out.push(char);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(40).collect();
    if out.is_empty() {
        "mac".to_owned()
    } else {
        out
    }
}

/// One report pulled to this computer.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Pulled {
    pub key: String,
    pub from: String,
    pub mac: String,
    pub sent: String,
    /// Its first lines: what went wrong.
    pub summary: String,
    /// Where it is on this computer.
    pub path: PathBuf,
}

fn cut(text: String) -> String {
    if text.len() <= MAX_BYTES {
        return text;
    }
    let mut end = MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default().to_owned()
}

fn from_line(app: &App) -> String {
    app.accounts.person().map_or_else(
        || "unknown".to_owned(),
        |person| format!("{} <{}>", person.name, person.email),
    )
}

fn body(app: &App, report: &str, now: u64) -> String {
    cut(format!(
        "From: {}\nMac: {}\nEdit: {}\nSent: {}\n\n{}",
        from_line(app),
        app.machine,
        current_build(),
        iso(now),
        report.trim()
    ))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, text))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Sends a report to the team (and keeps a copy here); where it went.
pub async fn send(app: &App, report: &str) -> Result<String, String> {
    send_report(app, report, true).await
}

/// Dec 18: Agent reports had no sender after the port. The caller keeps the report if upload fails.
pub async fn send_agent(app: &App, report: &str) -> Result<String, String> {
    send_report(app, report, false).await
}

async fn send_report(app: &App, report: &str, keep_copy: bool) -> Result<String, String> {
    if report.trim().is_empty() {
        return Err("the report is empty".to_owned());
    }
    if !app.accounts.status().signed_in() {
        return Err("Sign in to Edit to send a report.".to_owned());
    }
    let now = now_ms();
    let text = body(app, report, now);
    let key = format!("{PREFIX}{}/{}-{now}.txt", day(now), slug(&app.machine));
    if keep_copy {
        let local = app
            .store
            .home()
            .join("reports-sent")
            .join(format!("{}-{now}.txt", day(now)));
        write(&local, &text)?;
    }
    let length = text.chars().count();
    app.cloud
        .upload_bytes(text.into_bytes(), &key)
        .await
        .map_err(|error| error.message().to_owned())?;
    diag::info(
        "reports",
        &format!("sent a problem report ({} characters)", length),
    );
    Ok(key)
}

/// This computer's latest report, in the cloud under its name, replacing the one before.
pub async fn publish_latest(app: &App, report: &str) -> Result<(), String> {
    if !app.cloud.enabled() {
        return Ok(());
    }
    let text = body(app, report, now_ms());
    write(
        &app.store.home().join("reports-sent").join("latest.txt"),
        &text,
    )?;
    app.cloud
        .upload_bytes(
            text.into_bytes(),
            &format!("{LATEST}{}.txt", slug(&app.machine)),
        )
        .await
        .map_err(|error| error.message().to_owned())
}

fn admin(app: &App) -> bool {
    app.accounts.status_json().get("admin") == Some(&Value::Bool(true))
}

fn pulled(key: &str, path: &Path) -> Pulled {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
            .unwrap_or("")
            .to_owned()
    };
    let rest = text.split_once("\n\n").map_or("", |(_, rest)| rest);
    let summary: String = rest
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect();
    Pulled {
        key: key.to_owned(),
        from: field("From"),
        mac: field("Mac"),
        sent: field("Sent"),
        summary,
        path: path.to_path_buf(),
    }
}

fn newest_first(mut out: Vec<Pulled>) -> Vec<Pulled> {
    out.sort_by(|a, b| b.sent.cmp(&a.sent));
    out
}

/// Every computer's latest report, newest first, fetched fresh to `<home>/reports-inbox/latest/`. Admins only.
pub async fn latest(app: &App) -> Result<Vec<Pulled>, String> {
    if !admin(app) {
        return Err(ADMINS_ONLY.to_owned());
    }
    latest_into(&app.cloud, &app.store.home().join("reports-inbox")).await
}

/// Every computer's latest report, fetched fresh into `<inbox>/latest/` (`edit-server remote latest`).
pub async fn latest_into(cloud: &crate::cloud::Cloud, inbox: &Path) -> Result<Vec<Pulled>, String> {
    let inbox = inbox.join("latest");
    std::fs::create_dir_all(&inbox).map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    for object in cloud
        .list(LATEST)
        .await
        .map_err(|error| error.message().to_owned())?
    {
        let name = object
            .key
            .strip_prefix(LATEST)
            .unwrap_or(&object.key)
            .replace('/', "_");
        let path = inbox.join(name);
        let _ = std::fs::remove_file(&path);
        cloud
            .download(&object.key, &path, None)
            .await
            .map_err(|error| error.message().to_owned())?;
        out.push(pulled(&object.key, &path));
    }
    Ok(newest_first(out))
}

/// The team's reports of the last `days` days (1–60), newest first, fetched to `<home>/reports-inbox/` (each once).
pub async fn pull(app: &App, days: u64) -> Result<Vec<Pulled>, String> {
    if !admin(app) {
        return Err(ADMINS_ONLY.to_owned());
    }
    pull_into(&app.cloud, &app.store.home().join("reports-inbox"), days).await
}

/// The team's reports of the last `days` days, fetched into `inbox` (each once: `edit-server remote reports`).
pub async fn pull_into(
    cloud: &crate::cloud::Cloud,
    inbox: &Path,
    days: u64,
) -> Result<Vec<Pulled>, String> {
    std::fs::create_dir_all(inbox).map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    let now = now_ms();
    for back in 0..days.clamp(1, 60) {
        let prefix = format!("{PREFIX}{}/", day(now.saturating_sub(back * 86_400_000)));
        for object in cloud
            .list(&prefix)
            .await
            .map_err(|error| error.message().to_owned())?
        {
            let name = object
                .key
                .strip_prefix(PREFIX)
                .unwrap_or(&object.key)
                .replace('/', "_");
            let path = inbox.join(name);
            if !path.exists() {
                cloud
                    .download(&object.key, &path, None)
                    .await
                    .map_err(|error| error.message().to_owned())?;
            }
            out.push(pulled(&object.key, &path));
        }
    }
    Ok(newest_first(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_name_computers() {
        assert_eq!(slug("JJ's MacBook Pro"), "jj-s-macbook-pro");
        assert_eq!(slug("!!!"), "mac");
    }
}
