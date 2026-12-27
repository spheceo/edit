//! What an admin can ask a teammate's Edit to do besides updating (remote_actions.ts), so whatever goes wrong on
//! their computer can be found, fixed in code and shipped, and unblocked from here:
//!   - diagnostics: a report that leads with what needs attention (the disk, the sign-in, setup, syncs that stopped,
//!     work put off), then the machine, the work under way, every recurring error grouped with its count and latest
//!     example, projects, jobs, timings and the log;
//!   - resume <project>: a project only here goes to the cloud;
//!   - unstick: syncs waiting out a failure and work put off tried again now, the cache cleaned when the disk is
//!     nearly full;
//!   - restart: Edit started again in place, only when nothing's running;
//!   - update-when-idle: the update installs itself once nobody has used the window for 20 minutes and nothing a
//!     restart would cut off runs (an agent turn, a script's build, an export: #195) (`<home>/update-when-idle.json`,
//!     kept across restarts).
//!
//! A report says what Edit is doing, never when its person was last at the computer or what else runs there; it leaves
//! only as `report_for_team` writes it.
//!
//! The latest report is kept in the cloud while Edit runs (`keep_latest`: looked at every five minutes, sent when
//! what needs attention changed or nine minutes passed), and the log goes up on the same beat (log_ship.rs).

mod edit_time;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::current_build;
use crate::files::now_ms;
use crate::{diag, App};

/// Idle: nobody has used the window this long; every kind of work carries on after an update.
pub const IDLE_MS: u64 = 20 * 60_000;
/// Under this much free disk, Edit can't import or export.
const LOW_DISK: u64 = 5_000_000_000;
/// A big file of the team's this week: what "footage is kept here" is checked against.
const TYPICAL_FILE_BYTES: f64 = 5.5e9;
const LATEST_EVERY: Duration = Duration::from_secs(5 * 60);
const LATEST_AT_LEAST_MS: u64 = 9 * 60_000;

fn gb(bytes: f64) -> String {
    format!("{:.1} GB", bytes / 1e9)
}

fn free_disk(app: &App) -> Option<u64> {
    Some(crate::cache_cleanup::free_bytes(&app.store.cache_dir())).filter(|free| *free > 0)
}

/// This computer checked against Edit's own rules, as its report says them: what Edit keeps free here against what
/// is, how fast footage comes down, waits that aren't moving and the team's live line. Plain lines.
pub fn self_check(app: &App) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(free) = free_disk(app) {
        let keep = app
            .cloud_media
            .keep_free
            .load(std::sync::atomic::Ordering::Relaxed);
        let room = free as f64 - keep as f64;
        if room < 2e9 {
            out.push(format!(
                "Edit keeps {} free here and {} are free: nothing new is kept on this computer, footage streams.",
                gb(keep as f64),
                gb(free as f64)
            ));
        } else if room < TYPICAL_FILE_BYTES {
            out.push(format!(
                "Edit keeps {} free here and {} are free: footage over {} streams instead of being kept.",
                gb(keep as f64),
                gb(free as f64),
                gb(room)
            ));
        }
    }
    let speeds = crate::export_speeds::read(app.store.home());
    if let Some(down) = speeds
        .get("download_bps")
        .and_then(Value::as_f64)
        .filter(|down| *down > 0.0 && *down < 1e6)
    {
        out.push(format!(
            "Footage came down at {:.2} MB/s lately: a {} file takes {} min.",
            down / 1e6,
            gb(TYPICAL_FILE_BYTES),
            (TYPICAL_FILE_BYTES / down / 60.0).round()
        ));
    }
    // Waits that aren't moving: the same failure three times in a row on a piece of work.
    for job in app.jobs.list() {
        let same = job.args.get("same_count").and_then(Value::as_u64);
        if job.state != crate::jobs::State::Waiting || same.is_none_or(|same| same < 3) {
            continue;
        }
        let why = job
            .args
            .get("same_why")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| job.why.clone())
            .unwrap_or_default();
        out.push(format!(
            "Job {}: the same failure {} times in a row ({}).",
            job.key,
            same.unwrap_or(0),
            why.chars().take(160).collect::<String>()
        ));
    }
    let now = now_ms();
    for job in app.jobs.still(now) {
        out.push(format!("{}.", crate::jobs::still_line(&job, now)));
    }
    out.extend(crate::machines_line::report(app));
    out
}

/// Group imports waiting on the same resource so a machine report can explain the whole queue.
pub fn waiting_by_itself(app: &App) -> Vec<String> {
    let waiting: Vec<_> = app
        .jobs
        .list()
        .into_iter()
        .filter(|job| {
            job.state == crate::jobs::State::Waiting && (job.kind == "case" || job.kind == "script")
        })
        .collect();
    let on = |what: &str| {
        waiting
            .iter()
            .filter(|job| job.args.get("waiting_on").and_then(Value::as_str) == Some(what))
            .count()
    };
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let mut out = Vec::new();
    let room = on("room");
    if room > 0 {
        out.push(format!(
            "{} waiting for disk space. Edit checks again automatically.",
            plural(room, "import")
        ));
    }
    let credit = on("quota");
    if credit > 0 {
        out.push(format!(
            "The transcription plan is out of credit: {} waiting (top it up for the team; Edit tries again by itself).",
            plural(credit, "import")
        ));
    }
    let voice = on("voice");
    if voice > 0 {
        out.push(format!(
            "ElevenLabs is out of voice credit: {} waiting (top it up for the team; Edit tries again by itself).",
            plural(voice, "voice-over")
        ));
    }
    let drive = on("drive");
    if drive > 0 {
        out.push(format!(
            "Google Drive's download limit: {} waiting (Edit tries again by itself, or replace the file with a copy's link).",
            plural(drive, "import")
        ));
    }
    let encoder = on("encoder");
    if encoder > 0 {
        out.push(format!(
            "{} waiting for the hardware encoder (an export holds it): they carry on when it's free.",
            plural(encoder, "import")
        ));
    }
    out
}

/// What needs someone's attention on this computer, most likely to block work first.
pub fn attention(app: &App, setup: &[Value], relay_ok: bool) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(free) = free_disk(app).filter(|free| *free < LOW_DISK) {
        out.push(format!(
            "The disk has {} free: imports and exports fail under a few GB (unstick cleans the cache).",
            gb(free as f64)
        ));
    }
    out.extend(self_check(app));
    if app.accounts.person().is_none() {
        out.push("Nobody is signed in: the cloud, transcription and voices are off.".to_owned());
    }
    if !relay_ok {
        out.push(format!(
            "Edit's relay ({}) doesn't answer: transcription, voices and the cloud are off.",
            app.relay.url()
        ));
    }
    for check in setup {
        if check.get("ok") == Some(&Value::Bool(false)) {
            let text = |name: &str| check.get(name).and_then(Value::as_str).unwrap_or("");
            out.push(format!("{} isn't ready: {}", text("title"), text("fix")));
        }
    }
    for summary in app.store.list() {
        let status = app.cloud_projects.status(&summary.id);
        let message = status.get("message").and_then(Value::as_str).unwrap_or("");
        let sync = status.get("sync").and_then(Value::as_str).unwrap_or("?");
        if !message.is_empty() && sync != "synced" {
            out.push(format!(
                "Project {} \"{}\": cloud {sync}: {message}",
                summary.id, summary.name
            ));
        }
    }
    for job in app.jobs.given_up() {
        out.push(format!(
            "Job {}: not started again ({}).",
            job.key,
            job.given_up.as_deref().unwrap_or("given up")
        ));
    }
    for job in app.jobs.put_off_now() {
        let times = job.put_off.unwrap_or(0);
        let at = job.retry_at.map_or(String::new(), |at| {
            let iso = crate::jobs::iso(at);
            format!(
                " at {} UTC",
                iso.get(..16).unwrap_or(&iso).replace('T', " ")
            )
        });
        out.push(format!(
            "Job {}: put off {times} time{} ({}); tried again by itself{at} (unstick starts it now).",
            job.key,
            if times == 1 { "" } else { "s" },
            job.why.as_deref().unwrap_or("stopped")
        ));
    }
    out.extend(waiting_by_itself(app));
    out
}

/// The local time a log line's stamp says, as ms (its own clock; only compared with others of the same log).
fn stamp_ms(stamp: &str) -> Option<u64> {
    let date: Vec<u64> = stamp
        .get(..10)?
        .split('-')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    let time: Vec<u64> = stamp
        .get(11..19)?
        .split(':')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    let (&[year, month, day], &[hour, minute, second]) = (date.as_slice(), time.as_slice()) else {
        return None;
    };
    let key = format!("{year:04}-{month:02}-{day:02}T{hour:02}-{minute:02}-{second:02}Z");
    crate::log_ship::key_time(&key)
}

/// The warnings and errors of the last two days, each kind once with its count, and how many came since Edit last
/// started (`started`): a kind with none since is history, listed after those still happening.
pub fn problems(lines: &[String], now: u64, started: u64) -> Vec<String> {
    let Ok(line) = regex::Regex::new(
        r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)\.\d+ (ERROR|WARN) \[([\w-]+)\] (.*)$",
    ) else {
        return Vec::new();
    };
    let shapes: Vec<(regex::Regex, &str)> = [
        (r#""[^"]*""#, "\"…\""),
        (r"\bp\d{10,}-\d+\b", "<project>"),
        (
            r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
            "<script>",
        ),
        (r"(?i)\b[0-9a-f]{12,}\b", "<id>"),
        (r"\d+(\.\d+)?", "#"),
    ]
    .into_iter()
    .filter_map(|(pattern, with)| regex::Regex::new(pattern).ok().map(|re| (re, with)))
    .collect();
    // Local stamps against local `now` and `started`, shifted by this computer's zone.
    let zone = diag::zone_minutes(now) * 60_000;
    let local = |ms: u64| u64::try_from(i64::try_from(ms).unwrap_or(0) + zone).unwrap_or(0);
    let since = local(now).saturating_sub(48 * 3_600_000);
    let started = local(started);
    struct Group {
        count: usize,
        recent: usize,
        last: String,
        example: String,
        first_seen: usize,
    }
    let mut groups: Vec<(String, Group)> = Vec::new();
    for text in lines {
        let Some(found) = line.captures(text) else {
            continue;
        };
        let part = |n: usize| found.get(n).map_or("", |one| one.as_str());
        let at = stamp_ms(part(1)).unwrap_or(0);
        if at < since {
            continue;
        }
        let mut message = part(4).to_owned();
        for (re, with) in &shapes {
            message = re.replace_all(&message, *with).into_owned();
        }
        let shape = format!(
            "{} [{}] {}",
            part(2),
            part(3),
            message.chars().take(160).collect::<String>()
        );
        let example = format!(
            "{} [{}] {}",
            part(2),
            part(3),
            part(4).chars().take(300).collect::<String>()
        );
        let at_index = groups.len();
        let group = match groups.iter_mut().find(|(one, _)| *one == shape) {
            Some((_, group)) => group,
            None => {
                groups.push((
                    shape,
                    Group {
                        count: 0,
                        recent: 0,
                        last: String::new(),
                        example: String::new(),
                        first_seen: at_index,
                    },
                ));
                let Some((_, group)) = groups.last_mut() else {
                    continue;
                };
                group
            }
        };
        group.count += 1;
        if at >= started {
            group.recent += 1;
        }
        group.last = part(1).to_owned();
        group.example = example;
    }
    let mut groups: Vec<Group> = groups.into_iter().map(|(_, group)| group).collect();
    groups.sort_by(|a, b| {
        (b.recent > 0)
            .cmp(&(a.recent > 0))
            .then(b.count.cmp(&a.count))
            .then(b.last.cmp(&a.last))
            .then(a.first_seen.cmp(&b.first_seen))
    });
    groups
        .into_iter()
        .take(40)
        .map(|group| {
            let recent = if group.recent > 0 {
                format!("{} since Edit started", group.recent)
            } else {
                "none since Edit started".to_owned()
            };
            format!(
                "{:>5}× ({recent}) last {} · {}",
                group.count, group.last, group.example
            )
        })
        .collect()
}

/// The work under way: exports and the job table.
pub fn work(app: &App) -> Vec<String> {
    let running = app.exports.running();
    let mut out = vec![format!(
        "exports running: {}",
        if running.is_empty() { "no" } else { "yes" }
    )];
    for job in app.jobs.list() {
        // A finished import is kept only to show its lines on the page: not work under way.
        if job.kind == "case" && job.state == crate::jobs::State::Done {
            continue;
        }
        let mut line = format!("background job: {}", job.kind);
        if !job.project.is_empty() {
            line.push_str(&format!(" on {}", job.project));
        }
        line.push_str(&format!(": {}", job.state.name()));
        if let Some(step) = &job.step {
            line.push_str(&format!(", {step}"));
        }
        if let Some(error) = &job.error {
            line.push_str(&format!(" ({error})"));
        }
        if let Some(why) = &job.given_up {
            line.push_str(&format!(" (given up: {why})"));
        }
        out.push(line);
    }
    out
}

/// Each project here: its name and cloud state, one line each.
fn project_lines(app: &App, projects: &[crate::store::ProjectSummary]) -> Vec<String> {
    projects
        .iter()
        .map(|summary| {
            let status = app.cloud_projects.status(&summary.id);
            let where_ = if status.get("cloud") == Some(&Value::Bool(true)) {
                let sync = status.get("sync").and_then(Value::as_str).unwrap_or("?");
                match status.get("message").and_then(Value::as_str) {
                    Some(message) if !message.is_empty() => format!("cloud {sync} ({message})"),
                    _ => format!("cloud {sync}"),
                }
            } else {
                "only on this computer".to_owned()
            };
            format!("{} \"{}\" · {where_}", summary.id, summary.name)
        })
        .collect()
}

/// The log's last `count` lines: the file's (from before a restart too), else what's in memory.
fn log_tail(home: &Path, count: usize) -> Vec<String> {
    match std::fs::read(home.join("logs").join("edit.log")) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<String> = text
                .lines()
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
            lines
                .get(lines.len().saturating_sub(count)..)
                .unwrap_or_default()
                .to_vec()
        }
        Err(_) => diag::lines(count)
            .into_iter()
            .map(|line| serde_json::to_string(&line).unwrap_or_default())
            .collect(),
    }
}

/// `/api/setup`'s checks, asked of this server as the window asks.
async fn setup_checks(app: &App) -> Vec<Value> {
    if app.port() == 0 {
        return Vec::new();
    }
    let mut asked = app
        .relay
        .http()
        .get(format!("http://127.0.0.1:{}/api/setup", app.port()))
        .timeout(Duration::from_secs(15));
    if let Some(token) = &app.api_token {
        asked = asked.header(crate::http::host::API_TOKEN_HEADER, token);
    }
    let Ok(answer) = asked.send().await else {
        return Vec::new();
    };
    answer
        .bytes()
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.get("checks").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

/// This computer's report: what needs attention, the machine, the work under way, the problems, projects, jobs,
/// timings and the log.
pub async fn report(app: &App, why: &str) -> String {
    let home = app.store.home().to_path_buf();
    let (log, errors) = {
        let home = home.clone();
        tokio::task::spawn_blocking(move || {
            let log = log_tail(&home, 3000);
            let all = log_tail(&home, 200_000);
            let up = u64::try_from(crate::diag::uptime() as i64).unwrap_or(0);
            let now = now_ms();
            (log, problems(&all, now, now.saturating_sub(up)))
        })
        .await
        .unwrap_or_default()
    };
    let slow: Vec<String> = diag::timings()
        .into_iter()
        .take(30)
        .map(|timing| serde_json::to_string(&timing).unwrap_or_default())
        .collect();
    let setup = setup_checks(app).await;
    let began = now_ms();
    let relay_ok = app.relay.health(Duration::from_secs(10)).await.is_some();
    let relay_ms = now_ms().saturating_sub(began);
    let status = app.accounts.status_json();
    let free = free_disk(app);
    let mut needs = attention(app, &setup, relay_ok);
    // Dec 18: remote diagnostics stopped reporting when the GPU stopped answering.
    if let Some(since) = edit_engine::gpu::down() {
        needs.push(format!(
            "GPU not responding since {}. Restart this computer.",
            crate::events::clock(since)
        ));
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let perms: Vec<String> = status
        .get("perms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|perm| perm.as_str().map(str::to_owned))
        .collect();
    let email = app.accounts.email().unwrap_or_else(|| "nobody".to_owned());
    let admin = if status.get("admin") == Some(&Value::Bool(true)) {
        " (admin)"
    } else {
        ""
    };
    let mut out = vec![
        why.to_owned(),
        format!(
            "Edit {} · {} {} · up {}",
            current_build(),
            diag::os_name(),
            diag::arch_name(),
            diag::human(diag::uptime())
        ),
        String::new(),
        "Needs attention:".to_owned(),
    ];
    if needs.is_empty() {
        out.push("nothing found".to_owned());
    } else {
        out.extend(needs);
    }
    out.extend([
        String::new(),
        "Machine:".to_owned(),
        format!(
            "disk: {} free · load {:.2} on {cores} cores",
            free.map_or("?".to_owned(), |free| gb(free as f64)),
            crate::headroom::load_now()
        ),
        format!(
            "signed in: {email}{admin} · capabilities: {}",
            if perms.is_empty() {
                "none".to_owned()
            } else {
                perms.join(", ")
            }
        ),
        format!(
            "relay: {} ({})",
            if relay_ok {
                format!("answers in {relay_ms} ms")
            } else {
                "doesn't answer".to_owned()
            },
            app.relay.url()
        ),
    ]);
    for check in &setup {
        let ok = check.get("ok") == Some(&Value::Bool(true));
        let title = check.get("title").and_then(Value::as_str).unwrap_or("");
        out.push(format!("{}: {title}", if ok { "ok" } else { "NOT READY" }));
    }
    out.extend([String::new(), "Work under way:".to_owned()]);
    out.extend(work(app));
    out.extend([
        String::new(),
        "Problems in the last two days (each kind once, with its count):".to_owned(),
    ]);
    if errors.is_empty() {
        out.push("none".to_owned());
    } else {
        out.extend(errors);
    }
    out.extend([String::new(), "Projects:".to_owned()]);
    let projects = app.store.list();
    out.extend(project_lines(app, &projects));
    let chats = projects
        .into_iter()
        .map(|p| {
            let path = app.store.chat_path(&p.id);
            (p.id, p.name, path)
        })
        .collect();
    let times = tokio::task::spawn_blocking(move || edit_time::report_lines(chats, now_ms()))
        .await
        .unwrap_or_default();
    out.extend([
        String::new(),
        "Agent time (the last week's edits, every turn added up):".to_owned(),
    ]);
    if times.is_empty() {
        out.push("none".to_owned());
    } else {
        out.extend(times);
    }
    out.extend([String::new(), "Timings:".to_owned()]);
    out.extend(slow);
    out.extend([String::new(), "Log:".to_owned()]);
    out.extend(log);
    out.join("\n")
}

/// `report` as it may leave this computer (diag/for_team.rs), `why` with it. What every report sent or answered is.
pub async fn report_for_team(app: &App, why: &str) -> String {
    let text = report(app, why).await;
    tokio::task::spawn_blocking(move || diag::for_team(&text))
        .await
        .unwrap_or_default()
}

/// Sends this computer's report to the team's reports; where it went.
pub async fn diagnostics(app: &App) -> Result<String, String> {
    let text = report_for_team(
        app,
        "Diagnostics asked for by an admin (edit remote diagnostics).",
    )
    .await;
    crate::problem_reports::send(app, &text).await
}

/// The part of a report that says what needs attention: a change sends the latest at once.
fn needs_of(text: &str) -> String {
    let from = text.find("Needs attention:").unwrap_or(0);
    let to = text.find("Machine:").unwrap_or(text.len()).max(from);
    text.get(from..to).unwrap_or("").to_owned()
}

/// Keeps this computer's latest report in the cloud while Edit runs, and its log going up on the same beat. Once.
/// Never on a trial server or a test's temporary home.
pub fn keep_latest(app: &Arc<App>) {
    if std::env::var("EDIT_TRIALS").as_deref() == Ok("1")
        || crate::keychain::temporary(app.store.home())
    {
        return;
    }
    crate::log_ship::start(app, None);
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut sent = String::new();
        let mut sent_at = 0;
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            let Some(app) = weak.upgrade() else { return };
            if let Some(round) = app
                .cloud
                .enabled()
                .then(|| app.relay.outages.transfer_poll())
                .flatten()
            {
                let text = report_for_team(
                    &app,
                    "Kept up to date by Edit itself (the latest from this computer).",
                )
                .await;
                let needs = needs_of(&text);
                if needs != sent || now_ms().saturating_sub(sent_at) >= LATEST_AT_LEAST_MS {
                    match crate::problem_reports::publish_latest(&app, &text).await {
                        Ok(()) => {
                            sent = needs;
                            sent_at = now_ms();
                        }
                        Err(error) if round.quiet(&error) => {}
                        Err(error) => diag::warn(
                            "reports",
                            &format!("keeping this computer's latest report: {error}"),
                        ),
                    }
                }
            }
            drop(app);
            tokio::time::sleep(LATEST_EVERY).await;
            let Some(app) = weak.upgrade() else { return };
            let Some(_round) = app.relay.outages.transfer_poll() else {
                continue;
            };
            crate::log_ship::ship(&app).await;
        }
    });
}

/// Picks up `id`: a project only on this computer goes to the cloud first, so the team can open it. What happened.
pub async fn resume(app: &Arc<App>, id: &str) -> Result<String, String> {
    let Some(name) = app
        .store
        .list()
        .into_iter()
        .find(|summary| summary.id == id)
        .map(|summary| summary.name)
    else {
        return Err(format!(
            "There's no project or script {id} on this computer."
        ));
    };
    let mut done = Vec::new();
    let status = app.cloud_projects.status(id);
    if app.cloud_projects.on() && status.get("cloud") != Some(&Value::Bool(true)) {
        crate::cloud_projects::move_to_cloud(app, id, true)
            .await
            .map_err(|refused| format!("{refused:?}"))?;
        done.push("moved to the cloud".to_owned());
    }
    let woke: Vec<String> = app
        .jobs
        .list()
        .into_iter()
        .filter(|job| job.project == id && job.state == crate::jobs::State::Waiting)
        .filter(|job| app.jobs.wake_now(&job.key, "an admin resumed it"))
        .map(|job| job.key)
        .collect();
    if !woke.is_empty() {
        done.push(format!("{} tried again now", woke.join(", ")));
    }
    let status = app.cloud_projects.status(id);
    if let Some(message) = status
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
    {
        done.push(format!("cloud: {message}"));
    }
    if done.is_empty() {
        done.push("nothing was stopped".to_owned());
    }
    diag::info("remote", &format!("resume {id}: {}", done.join("; ")));
    Ok(format!("\"{name}\": {}", done.join("; ")))
}

/// Everything stuck on this computer, unstuck at once: what it did.
pub async fn unstick(app: &Arc<App>) -> String {
    let mut done = Vec::new();
    let projects = app.cloud_projects.retry_now();
    if projects > 0 {
        done.push(format!(
            "{projects} project sync{} waiting out a failure tried again",
            if projects == 1 { "" } else { "s" }
        ));
    }
    for job in app.jobs.put_off_now() {
        if app.jobs.wake_now(&job.key, "unstick") {
            done.push(format!("job {}: started again", job.key));
        }
    }
    if let Some(free) = free_disk(app).filter(|free| *free < LOW_DISK) {
        let app = Arc::clone(app);
        let said = tokio::task::spawn_blocking(move || {
            let context = crate::platform::cache_context(&app);
            app.platform.cleaner.clean(&context)
        })
        .await
        .unwrap_or_default();
        done.push(format!(
            "the disk had {} free: the cache cleaned ({said})",
            gb(free as f64)
        ));
    }
    let said = if done.is_empty() {
        "nothing was stuck".to_owned()
    } else {
        done.join("; ")
    };
    diag::info("remote", &format!("unstick: {said}"));
    said
}

/// What a restart would cut off now.
pub fn busy_with(app: &App) -> Vec<String> {
    let mut out = crate::waits::running_now(app);
    out.extend(
        app.effects
            .renders
            .drawing_projects()
            .into_iter()
            .map(|id| format!("effects for {id}")),
    );
    // An agent turn someone may be watching as it's written (a queued message or a retry about to go counts), and a
    // script Claude works on (#195).
    for turn in crate::update::turns_running(app) {
        if !out.contains(&turn) {
            out.push(turn);
        }
    }
    out
}

/// Starts Edit again in place once the answer has gone back, unless something's running (it would be cut off).
pub fn restart(app: &Arc<App>) -> Result<String, String> {
    let running = busy_with(app);
    if !running.is_empty() {
        return Err(format!(
            "Not restarted: {} would be cut off. Try again when it's done, or unstick first.",
            running.join(", ")
        ));
    }
    diag::info("remote", "restarting, as an admin asked");
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let Some(app) = weak.upgrade() else { return };
        // Looked at again: work that started in the 3 s isn't cut off either.
        let started = busy_with(&app);
        if started.is_empty() {
            crate::update::restart_soon(
                &app,
                Duration::ZERO,
                "an admin asked for a restart from afar",
            );
        } else {
            diag::warn(
                "remote",
                &format!(
                    "not restarted after all: {} started meanwhile",
                    started.join(", ")
                ),
            );
        }
    });
    Ok("restarting in 3 s".to_owned())
}

fn idle_intent(app: &App) -> PathBuf {
    app.store.home().join("update-when-idle.json")
}

/// Whether an update asked for "when idle" is still waited for.
pub fn update_waits_for_idle(app: &App) -> bool {
    idle_intent(app).exists()
}

pub fn forget_update_when_idle(app: &App) {
    let _ = std::fs::remove_file(idle_intent(app));
}

/// Whether this computer is idle now: nobody used the window for `IDLE_MS` (or since Edit started, that long ago),
/// and nothing runs that a restart would cut off (an agent turn, a script's build, an export, a share: #195).
pub fn idle_now(app: &App) -> (bool, String) {
    let busy = busy_with(app);
    if !busy.is_empty() {
        return (false, format!("{} running", busy.join(", ")));
    }
    let now = now_ms();
    let up = u64::try_from(app.started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let used = app
        .platform
        .used_at()
        .unwrap_or_else(|| now.saturating_sub(up));
    let since = now.saturating_sub(used);
    if since < IDLE_MS {
        // Not when: nobody is told how long ago someone was at their computer.
        return (false, "Edit is in use".to_owned());
    }
    (true, "idle".to_owned())
}

/// Asked from afar: the update waits for idle, kept across restarts, looked at every minute.
pub fn update_when_idle(app: &Arc<App>) -> Result<String, String> {
    std::fs::write(idle_intent(app), json!({ "at": now_ms() }).to_string())
        .map_err(|error| error.to_string())?;
    watch_idle(app);
    let (_, why) = idle_now(app);
    diag::info("remote", &format!("update when idle asked ({why})"));
    Ok(format!(
        "will update once idle (nobody using the window for {} min and nothing running that an update would lose); now: {why}",
        IDLE_MS / 60_000
    ))
}

/// Looks every minute whether an update asked for "when idle" can go in; started at boot, so an intent survives
/// restarts. Once per server.
pub fn watch_idle(app: &Arc<App>) {
    if app
        .updater
        .watching_idle
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return;
    }
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let Some(app) = weak.upgrade() else { return };
            // `edit update --restart-when-idle`: the build is installed already; only this server, on the one
            // before it, starts again (the window opens the new app; a headless server becomes the new binary).
            let restart = app.store.home().join("restart-when-idle.json");
            if restart.exists() && idle_now(&app).0 {
                match crate::update::restart_program() {
                    Ok(exe) => {
                        if let Err(error) = std::fs::remove_file(&restart) {
                            diag::warn("remote", &format!("restart when idle: {error}"));
                            continue;
                        }
                        diag::info(
                            "remote",
                            "restart when idle: idle, starting again on the installed build",
                        );
                        crate::update::restart_into(
                            &app,
                            exe,
                            "a restart asked for once nothing ran",
                        );
                        return;
                    }
                    Err(error) => diag::warn("remote", &format!("restart when idle: {error}")),
                }
            }
            // What an admin asked for goes with their access (support.rs).
            if !crate::support::later_allowed(&app).await || !update_waits_for_idle(&app) {
                continue;
            }
            let Ok(status) = crate::update::refreshed(&app).await else {
                // Offline or the channel changed. The request is still pending.
                continue;
            };
            let latest = status.get("latest").and_then(Value::as_str).unwrap_or("");
            if status.get("enabled") != Some(&Value::Bool(true))
                || latest.is_empty()
                || latest == current_build()
            {
                let _ = std::fs::remove_file(idle_intent(&app));
                diag::info(
                    "remote",
                    &format!(
                        "update when idle: nothing newer than {}; forgotten",
                        current_build()
                    ),
                );
                continue;
            }
            if !idle_now(&app).0 {
                continue;
            }
            if status.get("phase").and_then(Value::as_str) != Some("idle") {
                continue;
            }
            diag::info(
                "remote",
                &format!("update when idle: idle, installing {latest}"),
            );
            // The download happens asynchronously. Leave the marker for a
            // retry on failure. Clear it only when the new build is installed
            // and the machine is still idle.
            let weak = Arc::downgrade(&app);
            let can_restart = Arc::new(move || {
                let Some(app) = weak.upgrade() else {
                    return false;
                };
                if !idle_now(&app).0 {
                    return false;
                }
                let _ = std::fs::remove_file(idle_intent(&app));
                true
            });
            if let Err(error) = crate::update::install(&app, Some(can_restart)).await {
                diag::warn(
                    "remote",
                    &format!("update when idle: {error}; trying again when idle"),
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problems_group_by_shape() {
        let now = now_ms();
        let stamp = diag::stamp(now.saturating_sub(60_000));
        let stamp = stamp.get(..19).unwrap_or_default();
        let lines = vec![
            format!("{stamp}.001 WARN [cloud] upload 12 of p1234567890-1 failed"),
            format!("{stamp}.002 WARN [cloud] upload 13 of p1234567891-2 failed"),
            format!("{stamp}.003 ERROR [jobs] \"x\" broke"),
            "not a line".to_owned(),
        ];
        let grouped = problems(&lines, now, 0);
        assert_eq!(grouped.len(), 2);
        assert!(grouped
            .first()
            .is_some_and(|first| first.contains("    2×")));
    }
}
