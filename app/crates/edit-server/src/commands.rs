//! The server program's own commands (MIGRATION.md S10). The `edit` command (crates/edit-cli) stays small and quick:
//! it never links the engine, the GPU or TLS, so what needs them is handed to the server program, which is
//! `edit-server` in a Linux release and the window's binary on a Mac (Edit.app's `Contents/MacOS/edit-window`, or
//! `edit-window` beside `edit`), whose `main` sends these words here:
//!
//!   serve [--port N] [--host NAME] [--home DIR | --dev] [--web DIR] [--service]
//!       Edit's server until Ctrl-C, SIGTERM or `edit stop`. One per machine: a port already served is refused,
//!       but the login service (`--service`, host mode) waits for it to be free (the window's own server, until
//!       it quits). Started by the window, launchd or systemd (`EDIT_ADOPT_SHELL_ENV=1`) it borrows the login
//!       shell's PATH and keys; in a terminal, signing in is a code printed there.
//!   cloud url|put|get|head|ls|rm|convex …
//!       Edit's cloud storage (R2) and Convex through a relay, by hand (`EDIT_RELAY_TOKEN`).
//!   update [--home DIR] [--channel nightly|stable] [--to TAG] [--check] [--quiet]
//!       What `edit update` runs: the newest build (or TAG) installed where this program lives, one JSON line said.
//!   support status|projects|diagnostics|chat|ask|stop … --url https://<device>.<tailnet>.ts.net
//!       An owner's already-shared Edit inspected or helped over Tailscale (support_cli.ts).
//!   remote devices|latest|logs|crashes|reports|diagnostics|live-logs|call|unstick|restart|update|… (remote_cli.rs)
//!       The team's computers, live through their tunnels or offline from the cloud, as the home's signed-in admin.
//!   launcher
//!       `edit` put first on PATH, and on Linux Edit in the desktop's apps (launcher.rs; a release's server does it
//!       quietly as it starts).
//!   --version

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{self, current_build, default_home, dev_home, Config, DEFAULT_PORT};

/// The first words that are the server program's (the window's `main` sends these here).
pub const COMMANDS: [&str; 10] = [
    "usage",
    "read-trace",
    "serve",
    "cloud",
    "update",
    "support",
    "launcher",
    "remote",
    "--version",
    "-V",
];

const USAGE: &str =
    "usage: edit-server serve [--port N] [--host NAME] [--home DIR | --dev] [--web DIR] [--service]
       edit-server cloud url|put|get|head|ls|rm|convex …
       edit-server update [--home DIR] [--channel nightly|stable] [--to TAG] [--check] [--quiet]
       edit-server support status|projects|diagnostics|chat|ask|stop … --url <url>
       edit-server usage [--hours N] [--refresh | --watch] [--include-other-claude]
       edit-server launcher
       edit-server remote devices|latest|logs|crashes|reports|diagnostics|live-logs|call|… (remote help)
       edit-server --version";

/// Runs `edit-server <args>`.
pub fn main(args: Vec<String>) -> ExitCode {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        // No runtime, sign-in or listening socket. The slim CLI uses the
        // installed trace reader even when the server is stopped.
        Some("read-trace") => match crate::log_read::offline(&args.collect::<Vec<_>>()) {
            Ok(value) => {
                println!("{value}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("edit: {error}");
                ExitCode::from(1)
            }
        },
        Some("usage") => on_runtime(crate::agent::plan_use::command(args.collect())),
        Some("serve") => serve(args.collect()),
        Some("cloud") => on_runtime(cloud(args.collect())),
        Some("update") => on_runtime(update(args.collect())),
        Some("support") => on_runtime(support(args.collect())),
        Some("remote") => on_runtime(crate::remote_cli::main(args.collect())),
        Some("launcher") => match crate::launcher::keep(&crate::config::default_home()) {
            Ok(Some(did)) => {
                println!("edit: {did} (a new terminal has it)");
                ExitCode::SUCCESS
            }
            Ok(None) => ExitCode::SUCCESS,
            Err(said) => {
                eprintln!("edit: {said}");
                ExitCode::from(1)
            }
        },
        Some("--version" | "-V" | "-v" | "version") => {
            println!("edit {}", current_build());
            ExitCode::SUCCESS
        }
        Some("--help" | "-h" | "help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Some(other) => {
            eprintln!("unknown command {other:?}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// A command's work on a runtime of its own: its failure said as `edit: …`, exit 1.
fn on_runtime(work: impl std::future::Future<Output = Result<(), String>>) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("edit: {error}");
            return ExitCode::from(2);
        }
    };
    match runtime.block_on(work) {
        Ok(()) => ExitCode::SUCCESS,
        Err(said) => {
            eprintln!("edit: {said}");
            ExitCode::from(1)
        }
    }
}

// ---------------------------------------------------------------------------------------------------- serve

/// `serve`'s options: the server's config, and whether it's the login service.
pub fn parse_serve(args: &[String]) -> Result<(Config, bool), String> {
    let mut config = Config::new(default_home());
    config.port = DEFAULT_PORT;
    let mut service = false;
    let mut at = args.iter();
    while let Some(arg) = at.next() {
        let mut value = |name: &str| {
            at.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--port" => {
                config.port = value("--port")?
                    .parse()
                    .map_err(|_| format!("--port is a number\n{USAGE}"))?;
            }
            "--host" => config.host = Some(value("--host")?),
            "--home" => config.home = crate::files::expand_home(&value("--home")?),
            "--dev" => config.home = dev_home(),
            "--web" => config.web = Some(PathBuf::from(value("--web")?)),
            "--service" => service = true,
            "--help" | "-h" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown option {other:?}\n{USAGE}")),
        }
    }
    Ok((config, service))
}

fn serve(args: Vec<String>) -> ExitCode {
    let (mut config, service) = match parse_serve(&args) {
        Ok(parsed) => parsed,
        Err(said) => {
            eprintln!("{said}");
            return ExitCode::from(2);
        }
    };
    // One server per machine: never a second beside an Edit already on the port (cli.ts `serve`).
    if config.host.is_none() && config::port_taken(config.port) {
        if !service {
            eprintln!(
                "edit: port {} is taken: Edit already runs there (edit status), and one per machine is the rule",
                config.port
            );
            return ExitCode::from(2);
        }
        // The login service: it waits for the Edit serving now (the window's own) and takes over when it goes.
        eprintln!(
            "edit: port {} is taken; serving once it's free",
            config.port
        );
        while config::port_taken(config.port) {
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    if std::env::var("EDIT_ADOPT_SHELL_ENV").as_deref() == Ok("1") {
        config::adopt_shell_env();
    } else {
        config.sign_in_on_terminal = true;
    }
    match edit_engine::util::start_media_guard().and_then(|()| crate::run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("edit-server: {error}");
            ExitCode::FAILURE
        }
    }
}

// ---------------------------------------------------------------------------------------------------- cloud

pub const CLOUD_HELP: &str = "edit cloud — Edit's cloud storage and Convex, through the relay

  edit cloud url KEY [GET|PUT|HEAD] [--expires SECS]   a presigned URL
  edit cloud put FILE KEY                              upload a file
  edit cloud put - KEY                                 upload stdin
  edit cloud get KEY FILE                              download (resumes)
  edit cloud head KEY | ls PREFIX | rm KEY…
  edit cloud convex query|mutation|action edit:NAME ['{\"args\":1}']

Keys start with edit/. Needs EDIT_RELAY_TOKEN (the relay's CLOUD_TOKEN);
EDIT_RELAY_URL picks another relay (e.g. http://localhost:8787 for wrangler dev).
";

/// `edit cloud …` (cloud.ts `runCli`): try the cloud by hand with a local relay's token.
async fn cloud(args: Vec<String>) -> Result<(), String> {
    let mut positional = Vec::new();
    let mut expires = None;
    let mut home = default_home();
    let mut at = args.iter();
    while let Some(arg) = at.next() {
        match arg.as_str() {
            "--expires" => {
                let seconds = at.next().ok_or("--expires takes seconds")?;
                let digits = seconds.strip_prefix('+').unwrap_or(seconds);
                expires = Some(
                    digits
                        .parse::<u64>()
                        .map_err(|_| "--expires takes seconds")?,
                );
            }
            // stdin is read whole, so its size is known.
            "--size" => {
                at.next();
            }
            "--home" => home = PathBuf::from(at.next().ok_or("--home needs a folder")?),
            "--port" => {
                at.next();
            }
            "--dev" => home = dev_home(),
            _ => positional.push(arg.clone()),
        }
    }
    let arg = |index: usize| positional.get(index).map(String::as_str);
    let need = |index: usize, what: &str| -> Result<String, String> {
        arg(index)
            .map(str::to_owned)
            .ok_or_else(|| format!("give {what}\n\n{CLOUD_HELP}"))
    };
    let Some(command) = arg(0) else {
        print!("{CLOUD_HELP}");
        return Ok(());
    };
    if !matches!(
        command,
        "url" | "put" | "get" | "head" | "ls" | "rm" | "convex"
    ) {
        print!("{CLOUD_HELP}");
        return Ok(());
    }
    if std::env::var("EDIT_RELAY_TOKEN").map_or(true, |token| token.is_empty()) {
        return Err("`edit cloud` needs EDIT_RELAY_TOKEN (a local relay's token): against the team's relay, use the running Edit (it's signed in)".to_owned());
    }
    let accounts = Arc::new(crate::accounts::Accounts::new(
        &home,
        crate::events::Events::default(),
        crate::kinds::Signed::default(),
    ));
    let relay = Arc::new(crate::relay::Relay::new(accounts));
    let cloud = Arc::new(crate::cloud::Cloud::new(relay, &home));
    let shown: crate::cloud::Report = Arc::new(|sent, total| {
        let mb = |bytes: u64| format!("{:.1}", bytes as f64 / 1e6);
        if total > 0 {
            eprint!("\r{} / {} MB   ", mb(sent), mb(total));
        } else {
            eprint!("\r{} MB   ", mb(sent));
        }
    });
    let said = |error: crate::cloud::CloudError| error.message().to_owned();
    let result: Value = match command {
        "url" => {
            let verb = match arg(2).unwrap_or("GET") {
                "GET" => crate::cloud::Verb::Get,
                "PUT" => crate::cloud::Verb::Put,
                "HEAD" => crate::cloud::Verb::Head,
                other => return Err(format!("unknown method {other}")),
            };
            let url = cloud
                .presign(&need(1, "a key")?, verb, expires, false)
                .await
                .map_err(said)?;
            Value::String(url)
        }
        "put" => {
            let source = need(1, "a file (or - for stdin)")?;
            let key = need(2, "a key")?;
            let sent = if source == "-" {
                let bytes = tokio::task::spawn_blocking(|| {
                    let mut bytes = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes).map(|_| bytes)
                })
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("reading stdin: {error}"))?;
                let size = bytes.len();
                cloud
                    .upload_bytes(bytes, &key)
                    .await
                    .map(|()| json!({ "key": key, "size": size }))
            } else {
                cloud
                    .upload_file(Path::new(&source), &key, Some(Arc::clone(&shown)), None)
                    .await
                    .map(|()| json!({ "key": key }))
            };
            eprintln!();
            sent.map_err(said)?
        }
        "get" => {
            let key = need(1, "a key")?;
            let dest = need(2, "a destination file")?;
            let got = cloud
                .download(&key, Path::new(&dest), Some(Arc::clone(&shown)))
                .await;
            eprintln!();
            got.map_err(said)?;
            json!({ "saved": dest })
        }
        "head" => match cloud.head(&need(1, "a key")?).await.map_err(said)? {
            None => Value::Null,
            Some(found) => {
                json!({ "size": found.size, "etag": found.etag, "contentType": found.content_type })
            }
        },
        "ls" => {
            let listed = cloud.list(&need(1, "a prefix")?).await.map_err(said)?;
            Value::Array(
                listed
                    .into_iter()
                    .map(|one| json!({ "key": one.key, "size": one.size }))
                    .collect(),
            )
        }
        "rm" => {
            let keys: Vec<String> = positional.iter().skip(1).cloned().collect();
            cloud.remove(&keys).await.map_err(said)?;
            json!({ "deleted": keys.len() })
        }
        _ => {
            let kind = need(1, "query, mutation or action")?;
            let path = need(2, "a path (edit:…)")?;
            let given = match arg(3) {
                Some(text) => {
                    serde_json::from_str(text).map_err(|error| format!("args: {error}"))?
                }
                None => json!({}),
            };
            cloud
                .convex(&kind, &path, &given)
                .await
                .map_err(|failure| failure.message())?
        }
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&result).unwrap_or_default()
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------------- update

/// `edit update`'s side here (cli_update.ts): the build asked for (or the channel's newest) installed where this
/// program lives when it's due, said as one JSON line for `edit`, which restarts the running Edit and says it in
/// words. A build that doesn't update itself (a source build) says so and installs nothing.
async fn update(args: Vec<String>) -> Result<(), String> {
    let mut home = default_home();
    let mut asked: Option<String> = None;
    let mut to: Option<String> = None;
    let mut check = false;
    let mut quiet = false;
    let mut at = args.iter();
    while let Some(arg) = at.next() {
        match arg.as_str() {
            "--home" => home = PathBuf::from(at.next().ok_or("--home needs a folder")?),
            "--dev" => home = dev_home(),
            "--channel" => {
                asked = Some(
                    at.next()
                        .ok_or("--channel needs nightly or stable")?
                        .clone(),
                )
            }
            "--to" => to = Some(at.next().ok_or("--to needs a tag")?.clone()),
            "--check" => check = true,
            "--quiet" => quiet = true,
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    if let Some(channel) = asked.as_deref() {
        if channel != "nightly" && channel != "stable" {
            return Err(format!("no channel {channel}: nightly or stable"));
        }
    }
    let installs = crate::update::release_build();
    let say = |value: Value| println!("{value}");
    if !check && !installs {
        say(json!({
            "current": current_build(),
            "updated": false,
            "says": format!("This build of Edit ({}) doesn't update itself; pull and rebuild.", current_build()),
        }));
        return Ok(());
    }
    let channel = asked
        .clone()
        .unwrap_or_else(|| crate::update::read_channel(&home));
    if !check && asked.is_some() {
        crate::update::write_channel(&home, &channel)?;
    }
    let release = match &to {
        Some(tag) => Some(crate::update::tagged(tag).await?),
        None => crate::update::newest(&channel).await?,
    };
    // A tag asked for is installed unless it's this one; a channel's newest only when it's ahead.
    let due = installs
        && release.as_ref().is_some_and(|release| match &to {
            Some(_) => release.tag != current_build(),
            None => crate::update::ahead_of_this(&release.tag),
        });
    let newest = release.as_ref().map(|release| release.tag.clone());
    if check || !due {
        say(
            json!({ "current": current_build(), "newest": newest, "channel": channel, "update": due, "updated": false }),
        );
        return Ok(());
    }
    let Some(release) = release else {
        return Ok(());
    };
    if !quiet {
        eprintln!("edit: installing {} over {}…", release.tag, current_build());
    }
    let staged = home.join("updates");
    let exe = crate::update::install_here(&release, &staged).await?;
    let bundle = crate::update::app_bundle(&exe).filter(|_| cfg!(target_os = "macos"));
    say(json!({
        "current": release.tag,
        "previous": current_build(),
        "channel": channel,
        "updated": true,
        "installed": exe,
        "bundle": bundle,
    }));
    Ok(())
}

// ---------------------------------------------------------------------------------------------------- support

pub const SUPPORT_HELP: &str = "edit support — help an owner-shared Edit over Tailscale

USAGE
  edit support status --url https://<device>.<tailnet>.ts.net
  edit support projects --url <url>
  edit support diagnostics --url <url>
  edit support chat <project id> --url <url>
  edit support ask <project id> --url <url> --message-file <text file>
  edit support stop <project id> --url <url>

The owner must share this HTTPS endpoint and grant your device access through
Tailscale. This command does not establish access or pair devices. Requests use
the running Edit's normal account permissions and cloud-project locks. Ask sends
one explicit message to that project's existing agent on the owner's Mac; it
does not retry on a dropped connection. Check chat before deciding to send again.
Output is JSON with URLs, tokens and credential fields redacted. No settings,
updates, login actions, shell commands or automatic repairs are exposed here.
";

/// Only an explicitly shared standard Tailscale HTTPS endpoint: never userinfo, a port, a path, a query or a fragment.
pub fn support_url(value: &str) -> Result<String, String> {
    let wrong =
        "--url must be https://<device>.<tailnet>.ts.net without credentials, a path or a query";
    let rest = value
        .strip_prefix("https://")
        .ok_or("--url must be the owner's HTTPS Tailscale endpoint")?;
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let label =
        regex::Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$").map_err(|e| e.to_string())?;
    let parts: Vec<String> = host.split('.').map(str::to_lowercase).collect();
    let [device, tailnet, ts, net] = parts.as_slice() else {
        return Err(wrong.to_owned());
    };
    if ts != "ts" || net != "net" || !label.is_match(device) || !label.is_match(tailnet) {
        return Err(wrong.to_owned());
    }
    Ok(format!("https://{device}.{tailnet}.ts.net"))
}

/// Diagnostics and agent replies can hold old logs: every credential-like field and value redacted here too.
pub fn redact_support(value: Value) -> Value {
    let secret_key = regex::Regex::new(
        r"(?i)authorization|token|password|cookie|secret|credential|api.?key|auth.?url|device.?code",
    );
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(redact_support).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| {
                    let hidden = secret_key.as_ref().is_ok_and(|re| re.is_match(&key));
                    let item = if hidden {
                        Value::String("[redacted]".to_owned())
                    } else {
                        redact_support(item)
                    };
                    (key, item)
                })
                .collect(),
        ),
        Value::String(text) => Value::String(redact_text(&text)),
        other => other,
    }
}

fn redact_text(text: &str) -> String {
    let mut out = crate::diag::scrub(text);
    let rules: [(&str, &str); 5] = [
        (
            r"(?i)\b(authorization|proxy-authorization|cookie|set-cookie)\s*:\s*[^\r\n]+",
            "$1: [redacted]",
        ),
        (r#"(?i)\bBearer\s+[^\s,;"']+"#, "Bearer [redacted]"),
        (
            r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",
            "[redacted]",
        ),
        (
            r"\b(?:sk-ant-|sk-proj-|sk-)[A-Za-z0-9_-]{10,}",
            "[redacted]",
        ),
        (
            r#"(?i)\b((?:access[_ -]?token|refresh[_ -]?token|api[_ -]?key|password|secret|cookie)["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;]+)"#,
            "${1}[redacted]",
        ),
    ];
    for (pattern, with) in rules {
        if let Ok(re) = regex::Regex::new(pattern) {
            out = re.replace_all(&out, with).into_owned();
        }
    }
    out
}

/// `edit support …` (support_cli.ts): one bounded HTTPS call per action, its answer as redacted JSON.
/// Keep only Edit's own session from the supplied endpoint. It remains
/// in memory for this invocation and is never included in command output.
fn support_session(headers: &reqwest::header::HeaderMap) -> Option<reqwest::header::HeaderValue> {
    let name = crate::http::host::SESSION_COOKIE;
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .find_map(|header| {
            let pair = header.to_str().ok()?.split(';').next()?.trim();
            let (key, token) = pair.split_once('=')?;
            if key != name
                || !(32..=128).contains(&token.len())
                || !token.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return None;
            }
            let mut value = reqwest::header::HeaderValue::from_str(pair).ok()?;
            value.set_sensitive(true);
            Some(value)
        })
}

async fn support(args: Vec<String>) -> Result<(), String> {
    if args
        .first()
        .is_none_or(|first| matches!(first.as_str(), "help" | "--help" | "-h"))
    {
        print!("{SUPPORT_HELP}");
        return Ok(());
    }
    let mut rest = args.into_iter();
    let command = rest.next().unwrap_or_default();
    if !matches!(
        command.as_str(),
        "status" | "projects" | "diagnostics" | "chat" | "ask" | "stop"
    ) {
        return Err("unknown support command; see edit support help".to_owned());
    }
    let needs_project = matches!(command.as_str(), "chat" | "ask" | "stop");
    let project = if needs_project { rest.next() } else { None };
    let id_shape = regex::Regex::new(r"^[a-zA-Z0-9_-]{1,120}$").map_err(|e| e.to_string())?;
    if needs_project && !project.as_deref().is_some_and(|id| id_shape.is_match(id)) {
        return Err("give the exact project id from support projects".to_owned());
    }
    let mut url = None;
    let mut message_file = None;
    while let Some(name) = rest.next() {
        let value = rest.next();
        let taken = match name.as_str() {
            "--url" => &mut url,
            "--message-file" => &mut message_file,
            _ => {
                return Err(
                    "expected --url <url> and, for ask only, --message-file <text file>".to_owned(),
                )
            }
        };
        match value {
            Some(value) if !value.starts_with("--") && taken.is_none() => *taken = Some(value),
            _ => {
                return Err(
                    "expected --url <url> and, for ask only, --message-file <text file>".to_owned(),
                )
            }
        }
    }
    let url = support_url(&url.ok_or("give the owner's shared endpoint with --url")?)?;
    if (command == "ask") != message_file.is_some() {
        return Err("--message-file is required for ask and only accepted by ask".to_owned());
    }
    // The explicit prompt is read and checked before the remote project is even looked up.
    let message = match &message_file {
        Some(path) => {
            let meta = std::fs::metadata(path).map_err(|error| format!("{path}: {error}"))?;
            if !meta.is_file() || meta.len() > 64 * 1024 {
                return Err(
                    "the support message must be a regular text file of at most 64 KiB".to_owned(),
                );
            }
            let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
            let text = text.trim().to_owned();
            if text.is_empty() {
                return Err("the support message must be nonempty and at most 64 KiB".to_owned());
            }
            Some(text)
        }
        None => None,
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())?;
    // The owner's shared UI sets the same HttpOnly session used by Edit's
    // own page. Stay on the one validated HTTPS host; never follow redirects.
    let page = client.head(format!("{url}/")).send().await.map_err(|_| {
        "The shared Edit could not be reached. Check the endpoint and Tailscale access."
    })?;
    if !page.status().is_success() {
        return Err(format!(
            "The shared Edit page refused the request ({}).",
            page.status().as_u16()
        ));
    }
    let session = support_session(page.headers());
    let request = |path: String, payload: Option<Value>| {
        let client = client.clone();
        let session = session.clone();
        let url = url.clone();
        async move {
            let posting = payload.is_some();
            let builder = match payload {
                None => client.get(format!("{url}{path}")),
                Some(body) => client
                    .post(format!("{url}{path}"))
                    .header("content-type", "application/json")
                    .body(body.to_string()),
            };
            let builder = match session {
                Some(value) => builder.header(reqwest::header::COOKIE, value),
                None => builder,
            };
            let answer = builder.header("accept", "application/json").send().await.map_err(|_| {
                if posting {
                    "No acknowledgement from the remote Edit. The command may have arrived; inspect support chat before sending again. Nothing was retried.".to_owned()
                } else {
                    "The shared Edit could not be reached. Check the endpoint, Tailscale access and that Edit is open.".to_owned()
                }
            })?;
            let status = answer.status();
            let text = answer.text().await.unwrap_or_default();
            let value: Value = serde_json::from_str(&text).map_err(|_| {
                format!(
                    "The shared endpoint did not return Edit JSON ({}). Check that Tailscale Serve points at Edit.",
                    status.as_u16()
                )
            })?;
            if !status.is_success() {
                let error = value
                    .get("error")
                    .map(|error| {
                        error
                            .as_str()
                            .map_or_else(|| error.to_string(), str::to_owned)
                    })
                    .unwrap_or_else(|| format!("request refused ({})", status.as_u16()));
                return Err(redact_text(&error));
            }
            Ok::<Value, String>(value)
        }
    };
    if let Some(project) = &project {
        // Not opened: GET /api/projects/{id} would change the owner's active project. The list honours their grants.
        let visible = request("/api/projects".to_owned(), None).await?;
        let listed = visible
            .get("projects")
            .and_then(Value::as_array)
            .is_some_and(|projects| {
                projects
                    .iter()
                    .any(|one| one.get("id").and_then(Value::as_str) == Some(project.as_str()))
            });
        if !listed {
            return Err(
                "That project is not in the remote account's visible project list.".to_owned(),
            );
        }
    }
    let id = project.unwrap_or_default();
    let value = match command.as_str() {
        "status" => json!({
            "health": request("/api/health".to_owned(), None).await?,
            "agent": request("/api/agent".to_owned(), None).await?,
        }),
        "projects" => request("/api/projects".to_owned(), None).await?,
        "diagnostics" => request("/api/diagnostics".to_owned(), None).await?,
        "chat" => request(format!("/api/projects/{id}/agent"), None).await?,
        "ask" => {
            request(
                format!("/api/projects/{id}/agent"),
                Some(json!({ "text": message })),
            )
            .await?
        }
        _ => request(format!("/api/projects/{id}/agent/stop"), Some(json!({}))).await?,
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&redact_support(value)).unwrap_or_default()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &[&str]) -> Vec<String> {
        text.iter().map(|one| (*one).to_owned()).collect()
    }

    #[test]
    fn serve_reads_its_options() {
        let (config, service) =
            parse_serve(&words(&["--port", "7710", "--home", "/tmp/h", "--service"])).unwrap();
        assert_eq!((config.port, service), (7710, true));
        assert_eq!(config.home, PathBuf::from("/tmp/h"));
        assert!(parse_serve(&words(&["--port", "x"])).is_err());
        assert!(parse_serve(&words(&["--nope"])).is_err());
        let (config, service) = parse_serve(&[]).unwrap();
        assert_eq!((config.port, service), (DEFAULT_PORT, false));
    }

    #[test]
    fn support_takes_only_a_tailnet_endpoint() {
        assert_eq!(
            support_url("https://mac.tail1234.ts.net").unwrap(),
            "https://mac.tail1234.ts.net"
        );
        assert!(support_url("https://mac.tail1234.ts.net/").is_ok());
        for wrong in [
            "http://mac.tail1234.ts.net",
            "https://user:pw@mac.tail1234.ts.net",
            "https://mac.tail1234.ts.net:8443",
            "https://mac.tail1234.ts.net/api",
            "https://mac.tail1234.ts.net?x=1",
            "https://example.com",
            "https://a.b.mac.tail1234.ts.net",
        ] {
            assert!(support_url(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn support_only_returns_the_shared_pages_edit_session_to_its_origin() {
        use reqwest::header::{HeaderMap, HeaderValue, SET_COOKIE};
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, HeaderValue::from_static("other=abc"));
        headers.append(SET_COOKIE, HeaderValue::from_static("edit_session=bad"));
        assert!(support_session(&headers).is_none());
        let value = "a".repeat(48);
        headers.append(SET_COOKIE, crate::http::host::session_cookie(&value));
        let got = support_session(&headers).unwrap();
        assert!(got.is_sensitive());
        assert_eq!(got.to_str().unwrap(), format!("edit_session={value}"));
    }

    #[test]
    fn support_answers_are_redacted() {
        let value = redact_support(json!({
            "token": "abc",
            "said": "Authorization: Bearer xyz and sk-ant-0123456789abcdef",
            "nested": [{ "api_key": "k", "ok": "fine" }],
        }));
        assert_eq!(value["token"], "[redacted]");
        assert_eq!(value["nested"][0]["api_key"], "[redacted]");
        assert_eq!(value["nested"][0]["ok"], "fine");
        let said = value["said"].as_str().unwrap();
        assert!(
            !said.contains("xyz") && !said.contains("sk-ant-0123"),
            "{said}"
        );
    }
}
