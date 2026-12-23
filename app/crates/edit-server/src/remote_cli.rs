//! `edit-server remote …` (`edit remote …`, and `app/scripts/remote.ts` for agents in this repo): the team's computers
//! reached through their Cloudflare Tunnels (tunnel.rs, the relay's `/v1/devices/all`), and what they sent to the cloud
//! read back offline (logs, crashes, problem reports). It replaces apps/server/scripts/remote.ts, with none of the Bun
//! server: the admin signed in to a home (`--home`, default `~/.edit-dev`) is renewed and used; the prod relay unless
//! `--dev`. What's read is kept under `<temp>/edit-remote/`. Somebody else's computer can be reached only while its
//! owner lets admins in ("Let admins access my computers", support.rs): the relay gives no address for the others, so
//! a request to one says why, and each request made is in its owner's history.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::files::now_ms;
use crate::problem_reports::slug;

/// The dev relay (`--dev`).
const DEV_RELAY: &str = "https://edit-relay-dev.sphe-g-personal.workers.dev";

pub const HELP: &str = "edit remote — the team's computers: live through their Cloudflare Tunnels, offline from the cloud

  devices                                   every computer: online, build, latest report, and its address or why it can't be reached
  latest [mac]                              offline latest report (\"needs attention\"), or one computer's whole
  logs <mac> [since=2h] [grep=re] [level=warn|error] [area=x] [job=id] [lines=500]
                                            shipped log, also offline (job=id looks back 30d unless since is given)
  crashes <mac> [days=7]                    macOS crash reports and unexpected stops
  reports [days]                            problem reports agents filed
  diagnostics <mac>                         live diagnostics over its tunnel
  live-logs <mac> [since=2h] [grep=re]      a live slice of its log over its tunnel
  call <mac> <METHOD> </api/…> [json]       any Edit route on it, over HTTPS
  unstick | restart [--now] [--hold <kinds>] | update [--now] [--hold <kinds>] | update-when-idle <mac>
  resume <mac> <id> | hold <mac> <kinds> | release <mac> | open <mac> | say <mac> <message…>
  sh <mac> <command…> [--seconds 60]

  --home DIR   the signed-in admin's Edit home (default ~/.edit-dev)
  --dev        the dev relay (default: prod's)
";

/// What one run asks.
struct Asked {
    home: PathBuf,
    dev: bool,
    hold: Option<String>,
    seconds: u64,
    now: bool,
    command: String,
    rest: Vec<String>,
}

fn parse(args: Vec<String>) -> Result<Asked, String> {
    let mut asked = Asked {
        home: crate::config::dev_home(),
        dev: false,
        hold: None,
        seconds: 60,
        now: false,
        command: String::new(),
        rest: Vec::new(),
    };
    let mut words = Vec::new();
    let mut at = args.into_iter();
    while let Some(arg) = at.next() {
        match arg.as_str() {
            "--home" => {
                asked.home = crate::files::expand_home(&at.next().ok_or("--home needs a folder")?)
            }
            "--dev" => asked.dev = true,
            "--hold" => asked.hold = Some(at.next().ok_or("--hold needs kinds (exports,imports)")?),
            "--seconds" => {
                asked.seconds = at
                    .next()
                    .and_then(|seconds| seconds.parse().ok())
                    .ok_or("--seconds needs a number")?;
            }
            "--now" => asked.now = true,
            _ => words.push(arg),
        }
    }
    let mut words = words.into_iter();
    asked.command = words.next().unwrap_or_else(|| "help".to_owned());
    asked.rest = words.collect();
    Ok(asked)
}

/// `key=value` words.
fn options(words: &[String]) -> std::collections::HashMap<String, String> {
    words
        .iter()
        .filter_map(|word| {
            let (key, value) = word.split_once('=')?;
            (!key.is_empty()).then(|| (key.to_owned(), value.to_owned()))
        })
        .collect()
}

/// "12 min ago", "3.4 h ago", "5 days ago".
fn ago(ms: f64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let since = now_ms() as f64 - ms;
    if !since.is_finite() || ms <= 0.0 {
        return "never".to_owned();
    }
    if since < 3_600_000.0 {
        format!("{} min ago", (since / 60_000.0).round())
    } else if since < 172_800_000.0 {
        format!("{:.1} h ago", since / 3_600_000.0)
    } else {
        format!("{} days ago", (since / 86_400_000.0).round())
    }
}

/// An ISO time (`2026-12-15T10:04:00.000Z`, UTC) in ms; 0 when it isn't one.
pub(crate) fn iso_ms(text: &str) -> f64 {
    let number =
        |from: usize, to: usize| text.get(from..to).and_then(|part| part.parse::<i64>().ok());
    let (Some(year), Some(month), Some(day)) = (number(0, 4), number(5, 7), number(8, 10)) else {
        return 0.0;
    };
    let (hour, minute, second) = (
        number(11, 13).unwrap_or(0),
        number(14, 16).unwrap_or(0),
        number(17, 19).unwrap_or(0),
    );
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    #[allow(clippy::cast_precision_loss)]
    let ms = ((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000) as f64;
    ms
}

/// The signed-in admin's cloud and token.
struct Signed {
    cloud: Arc<crate::cloud::Cloud>,
    relay: Arc<crate::relay::Relay>,
    token: String,
    http: reqwest::Client,
}

async fn sign_in(asked: &Asked) -> Result<Signed, String> {
    let accounts = Arc::new(crate::accounts::Accounts::new(
        &asked.home,
        crate::events::Events::default(),
        crate::kinds::Signed::default(),
    ));
    let relay = Arc::new(crate::relay::Relay::new(Arc::clone(&accounts)));
    if asked.dev {
        relay.set_url(DEV_RELAY);
    }
    let cloud = Arc::new(crate::cloud::Cloud::new(Arc::clone(&relay), &asked.home));
    accounts.renew().await;
    let status = accounts.status_json();
    if status.get("signed_in") != Some(&Value::Bool(true)) {
        return Err(format!(
            "nobody is signed in to {}: sign in to Edit there (or give --home)",
            asked.home.display()
        ));
    }
    if status.get("admin") != Some(&Value::Bool(true)) {
        let who = status
            .get("person")
            .and_then(|person| person.get("email"))
            .and_then(Value::as_str)
            .unwrap_or("this sign-in");
        return Err(format!("{who} isn't an admin"));
    }
    let token = accounts
        .access_token()
        .ok_or("no access token after renewing the sign-in")?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(
            asked.seconds.saturating_add(15).max(30),
        ))
        .build()
        .map_err(|error| error.to_string())?;
    Ok(Signed {
        cloud,
        relay,
        token,
        http,
    })
}

/// Where what's read is kept.
fn out_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("edit-remote");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Every computer with a tunnel: `{name, build, online, email, support}`, and `hostname` for one that can be reached.
async fn devices(signed: &Signed) -> Result<Vec<Value>, String> {
    let answer = signed
        .http
        .get(format!("{}/v1/devices/all", signed.relay.url()))
        .bearer_auth(&signed.token)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|error| format!("/v1/devices/all: {error}"))?;
    let status = answer.status().as_u16();
    let body = answer.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!("/v1/devices/all answered {status}: {body}"));
    }
    let value: Value = serde_json::from_str(&body).map_err(|error| error.to_string())?;
    Ok(value
        .get("devices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The one computer `name` means: its machine id, its name, or a unique part of its name or email.
pub fn find_device<'a>(all: &'a [Value], name: &str) -> Result<&'a Value, String> {
    let wanted = name.to_lowercase();
    let exact: Vec<&Value> = all
        .iter()
        .filter(|one| field(one, "machine") == name || slug(field(one, "name")) == slug(name))
        .collect();
    let found: Vec<&Value> = if exact.is_empty() {
        all.iter()
            .filter(|one| {
                field(one, "name").to_lowercase().contains(&wanted)
                    || field(one, "email").to_lowercase().contains(&wanted)
                    || field(one, "machine").starts_with(name)
            })
            .collect()
    } else {
        exact
    };
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no computer matches \"{name}\": {}",
            if all.is_empty() {
                "none".to_owned()
            } else {
                all.iter()
                    .map(|one| field(one, "name"))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        )),
        many => Err(format!(
            "\"{name}\" matches several computers: {}",
            many.iter()
                .map(|one| {
                    let email = field(one, "email");
                    format!(
                        "{} ({})",
                        field(one, "name"),
                        if email.is_empty() {
                            field(one, "machine")
                        } else {
                            email
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

async fn find(signed: &Signed, name: Option<&String>) -> Result<Value, String> {
    let name = name.ok_or("name a computer (devices lists them)")?;
    let all = devices(signed).await?;
    find_device(&all, name).cloned()
}

/// Why a computer can't be reached (the relay's devices.ts `Reach`), or None when it can.
fn shut(device: &Value) -> Option<&'static str> {
    if !field(device, "hostname").is_empty() {
        return None;
    }
    Some(match field(device, "support") {
        "old" => "its Edit is from before it could check who may reach it, and has to update first",
        "unknown" => "the accounts site couldn't say whether its owner allows it; try again",
        _ => "its owner doesn't let admins access their computers",
    })
}

/// A request to an Edit route through its computer's tunnel: its body, or a refusal with what it said.
async fn tunnel(
    signed: &Signed,
    device: &Value,
    method: &str,
    route: &str,
    body: Option<String>,
) -> Result<String, String> {
    if let Some(why) = shut(device) {
        return Err(format!("{} can't be reached: {why}", field(device, "name")));
    }
    let route = if route.starts_with('/') {
        route.to_owned()
    } else {
        format!("/{route}")
    };
    let url = format!("https://{}{route}", field(device, "hostname"));
    let method = reqwest::Method::from_bytes(method.to_uppercase().as_bytes())
        .map_err(|error| error.to_string())?;
    let mut request = signed.http.request(method, &url).bearer_auth(&signed.token);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body);
    }
    let answer = request
        .send()
        .await
        .map_err(|error| format!("{url}: {error}"))?;
    let status = answer.status().as_u16();
    let text = answer.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!(
            "{} ({url}) answered {status}: {text}",
            field(device, "name")
        ));
    }
    Ok(text)
}

/// The computer whose cloud reports `name` means (its slug, or a unique part of one).
async fn sent_from(signed: &Signed, name: Option<&String>) -> Result<String, String> {
    let name = name.ok_or("name a computer (latest lists them)")?;
    let prefix = "edit/reports/latest/";
    let macs: Vec<String> = signed
        .cloud
        .list(prefix)
        .await
        .map_err(|error| error.message().to_owned())?
        .into_iter()
        .filter_map(|one| crate::log_read::report_machine(&one.key))
        .collect();
    crate::log_read::named_mac(name, &macs)
}

fn log_lookback(options: &std::collections::HashMap<String, String>) -> Result<u64, String> {
    let default = if options.contains_key("job") {
        "30d"
    } else {
        "2h"
    };
    let since = options.get("since").map_or(default, String::as_str);
    crate::log_read::duration(since)
        .ok_or_else(|| format!("since={since} isn't a time: 30m, 2h, 1d"))
}

/// A macOS crash report's gist: the exception, why, and the crashing thread's first frames past the signal handler
/// (last_run.ts `crashSummary`). `None` when it can't be read.
pub fn crash_summary(text: &str) -> Option<String> {
    let body: Value =
        serde_json::from_str(text.split_once('\n').map_or("", |(_, rest)| rest)).ok()?;
    let exception = body.get("exception");
    let what = [
        exception
            .and_then(|one| one.get("type"))
            .and_then(Value::as_str),
        exception
            .and_then(|one| one.get("signal"))
            .and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let why = body
        .get("asi")
        .and_then(Value::as_object)
        .map(|asi| {
            asi.values()
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    let faulting = body
        .get("faultingThread")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let images = body.get("usedImages").and_then(Value::as_array);
    let frames: Vec<Value> = body
        .get("threads")
        .and_then(Value::as_array)
        .and_then(|threads| threads.get(usize::try_from(faulting).unwrap_or(0)))
        .and_then(|thread| thread.get("frames"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let handled = frames
        .iter()
        .position(|frame| frame.get("symbol").and_then(Value::as_str) == Some("_sigtramp"))
        .map_or(0, |at| at + 1);
    let shown: Vec<String> = frames
        .iter()
        .skip(handled)
        .map(|frame| {
            let image = frame
                .get("imageIndex")
                .and_then(Value::as_u64)
                .and_then(|index| {
                    images
                        .and_then(|images| images.get(usize::try_from(index).unwrap_or(usize::MAX)))
                })
                .and_then(|image| image.get("name"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            (frame, image)
        })
        .filter(|(_, image)| {
            !image
                .as_deref()
                .is_some_and(|image| image.starts_with("libsystem_"))
        })
        .take(6)
        .map(|(frame, image)| {
            let symbol = frame
                .get("symbol")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    frame
                        .get("imageOffset")
                        .and_then(Value::as_u64)
                        .map_or_else(|| "?".to_owned(), |offset| format!("+0x{offset:x}"))
                });
            format!("{symbol} in {}", image.as_deref().unwrap_or("?"))
        })
        .collect();
    let terminated = body
        .get("termination")
        .and_then(|one| one.get("indicator"))
        .and_then(Value::as_str)
        .unwrap_or("crashed");
    let at = if shown.is_empty() {
        String::new()
    } else {
        format!("at {}", shown.join(" < "))
    };
    Some(
        [
            if what.is_empty() {
                terminated.to_owned()
            } else {
                what
            },
            why,
            at,
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("; "),
    )
}

/// The lines of a "Needs attention:" report between that heading and "Machine:".
fn attention(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|line| *line == "Needs attention:")
        .map_or(0, |at| at + 1);
    let end = lines
        .iter()
        .position(|line| *line == "Machine:")
        .unwrap_or(lines.len());
    lines
        .get(start..end.max(start))
        .unwrap_or_default()
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| (*line).to_owned())
        .collect()
}

async fn run(asked: Asked) -> Result<(), String> {
    let signed = sign_in(&asked).await?;
    let out = out_dir();
    let rest = &asked.rest;
    match asked.command.as_str() {
        "devices" => {
            let inbox = out.join("home").join("reports-inbox");
            let (list, reports) = tokio::join!(
                devices(&signed),
                crate::problem_reports::latest_into(&signed.cloud, &inbox)
            );
            let reports = reports.unwrap_or_default();
            for one in list? {
                let report = reports
                    .iter()
                    .find(|report| slug(&report.mac) == slug(field(&one, "name")));
                let state = match one.get("online").and_then(Value::as_bool) {
                    Some(true) => "online ",
                    Some(false) => "offline",
                    None => "unknown",
                };
                let email = field(&one, "email");
                println!(
                    "{:<28} {state}  {:<10} {}{}{}",
                    field(&one, "name"),
                    one.get("build").and_then(Value::as_str).unwrap_or("-"),
                    shut(&one).unwrap_or(field(&one, "hostname")),
                    if email.is_empty() {
                        String::new()
                    } else {
                        format!("  ({email})")
                    },
                    report.map_or(String::new(), |report| format!(
                        "  report {}",
                        ago(iso_ms(&report.sent))
                    ))
                );
            }
        }
        "latest" => {
            let reports = crate::problem_reports::latest_into(
                &signed.cloud,
                &out.join("home").join("reports-inbox"),
            )
            .await?;
            match rest.first() {
                None => {
                    for one in &reports {
                        let text = std::fs::read_to_string(&one.path).unwrap_or_default();
                        println!(
                            "{} · {} · {}\n  {}",
                            slug(&one.mac),
                            one.from,
                            ago(iso_ms(&one.sent)),
                            attention(&text).join("\n  ")
                        );
                    }
                }
                Some(name) => {
                    let names: Vec<String> = reports.iter().map(|one| slug(&one.mac)).collect();
                    let mac = crate::log_read::named_mac(name, &names)?;
                    let one = reports
                        .iter()
                        .find(|one| slug(&one.mac) == mac)
                        .ok_or_else(|| format!("no latest report from {name}"))?;
                    println!("(sent {}, {})\n", ago(iso_ms(&one.sent)), one.sent);
                    println!("{}", std::fs::read_to_string(&one.path).unwrap_or_default());
                }
            }
        }
        "diagnostics" => {
            let device = find(&signed, rest.first()).await?;
            let text = tunnel(&signed, &device, "GET", "/remote/diagnostics", None).await?;
            let kept = out.join(format!("{}-{}.txt", slug(field(&device, "name")), now_ms()));
            let _ = std::fs::write(&kept, &text);
            println!("{text}");
            eprintln!("remote: kept in {}", kept.display());
        }
        "live-logs" => {
            let device = find(&signed, rest.first()).await?;
            let query: Vec<String> = options(rest.get(1..).unwrap_or_default())
                .into_iter()
                .map(|(key, value)| {
                    format!(
                        "{}={}",
                        crate::library::encode(&key),
                        crate::library::encode(&value)
                    )
                })
                .collect();
            let text = tunnel(
                &signed,
                &device,
                "GET",
                &format!("/remote/logs?{}", query.join("&")),
                None,
            )
            .await?;
            let data: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
            let lines: Vec<&str> = data
                .get("lines")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            println!("{}", lines.join("\n"));
            eprintln!(
                "remote: {} matched ({} shown)",
                data.get("matched").and_then(Value::as_u64).unwrap_or(0),
                lines.len()
            );
        }
        "call" => {
            let device = find(&signed, rest.first()).await?;
            let (Some(method), Some(route)) = (rest.get(1), rest.get(2)) else {
                return Err("call <mac> <METHOD> </api/…> [json]".to_owned());
            };
            println!(
                "{}",
                tunnel(&signed, &device, method, route, rest.get(3).cloned()).await?
            );
        }
        "unstick" | "restart" | "update" | "update-when-idle" | "resume" | "hold" | "release"
        | "open" | "say" | "sh" => {
            let device = find(&signed, rest.first()).await?;
            let words: Vec<String> = rest.get(1..).unwrap_or_default().to_vec();
            let mut payload = json!({ "do": asked.command });
            if let Some(fields) = payload.as_object_mut() {
                match asked.command.as_str() {
                    "resume" => {
                        fields.insert("project".to_owned(), json!(words.first()));
                    }
                    "hold" => {
                        fields.insert("what".to_owned(), json!(words));
                    }
                    "say" => {
                        fields.insert("message".to_owned(), json!(words.join(" ")));
                    }
                    "sh" => {
                        fields.insert("command".to_owned(), json!(words.join(" ")));
                        fields.insert("seconds".to_owned(), json!(asked.seconds));
                    }
                    "restart" | "update" => {
                        if asked.now {
                            fields.insert("now".to_owned(), json!(true));
                        }
                        if let Some(hold) = &asked.hold {
                            fields.insert(
                                "hold".to_owned(),
                                json!(hold.split(',').collect::<Vec<_>>()),
                            );
                        }
                    }
                    _ => {}
                }
            }
            let text = tunnel(
                &signed,
                &device,
                "POST",
                "/remote/admin",
                Some(payload.to_string()),
            )
            .await?;
            let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            match (
                data.get("output").and_then(Value::as_str),
                data.get("detail").and_then(Value::as_str),
            ) {
                (Some(output), _) => println!("{output}"),
                (None, Some(detail)) => println!("{detail}"),
                _ => println!("{text}"),
            }
        }
        "logs" => {
            let mac = sent_from(&signed, rest.first()).await?;
            let given = options(rest.get(1..).unwrap_or_default());
            let since = log_lookback(&given)?;
            let from = now_ms().saturating_sub(since);
            let dir = out.join("logs").join(&mac);
            let job = if let Some(name) = given.get("job") {
                let paths = crate::log_ship::pull_from(
                    &signed.cloud,
                    crate::log_ship::LOGS,
                    &mac,
                    from,
                    &dir,
                    ".timings.gz",
                )
                .await?;
                let spans = crate::log_read::sent_spans(&paths)?;
                Some(crate::log_read::find_job(&spans, name, Some(&mac))?)
            } else {
                None
            };
            let from = job.as_ref().map_or(from, |j| j.1.from);
            let files = crate::log_ship::pull_from(
                &signed.cloud,
                crate::log_ship::LOGS,
                &mac,
                from,
                &dir,
                ".log.gz",
            )
            .await?;
            crate::log_read::require_logs(&files, &mac, from)?;
            let query = crate::log_read::LogQuery {
                from,
                level: given.get("level").map(|level| level.to_lowercase()),
                area: given.get("area").cloned(),
                grep: given.get("grep").cloned(),
                job: given.get("job").cloned(),
                limit: given
                    .get("lines")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(500)
                    .max(1),
            };
            let crate::log_read::Picked {
                matched,
                lines,
                notes,
                job,
            } = crate::log_read::sent_logs(&files, &query, job)?;
            let kept = out.join(format!("{mac}-log-{}.log", now_ms()));
            std::fs::write(&kept, format!("{}\n", lines.join("\n")))
                .map_err(|error| format!("{}: {error}", kept.display()))?;
            for note in notes {
                eprintln!("remote: {note}");
            }
            let about = job.map_or_else(String::new, |job| format!(" (job {})", job.id));
            println!("{}", lines.join("\n"));
            eprintln!(
                "remote: {matched} line(s) matched{about}; kept in {}",
                kept.display()
            );
        }
        "crashes" => {
            let mac = sent_from(&signed, rest.first()).await?;
            let days = options(rest.get(1..).unwrap_or_default())
                .get("days")
                .and_then(|days| days.parse::<u64>().ok())
                .filter(|days| *days > 0)
                .unwrap_or(7);
            let dir = out.join("crashes").join(&mac);
            let files = crate::log_ship::pull_from(
                &signed.cloud,
                crate::log_ship::CRASHES,
                &mac,
                now_ms().saturating_sub(days.saturating_mul(86_400_000)),
                &dir,
                "",
            )
            .await?;
            if files.is_empty() {
                println!("no crash or unexpected stop from {mac} in {days} days");
            }
            for file in files {
                let Ok((_, _, lines)) = crate::log_ship::read_sent(&file) else {
                    continue;
                };
                let whole = lines.join("\n");
                let plain = PathBuf::from(file.to_string_lossy().trim_end_matches(".gz"));
                let _ = std::fs::write(&plain, format!("{whole}\n"));
                let name = file.to_string_lossy().into_owned();
                let body = if name.ends_with(".ips.gz") {
                    crash_summary(&whole)
                        .unwrap_or_else(|| "a crash report this can't read".to_owned())
                } else {
                    whole
                };
                let at =
                    crate::log_ship::key_time(&name).map_or_else(String::new, crate::jobs::iso);
                println!(
                    "== {at} · {} ({})\n{body}\n",
                    plain
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    plain.display()
                );
            }
        }
        "reports" => {
            let days = rest
                .first()
                .and_then(|days| days.parse::<u64>().ok())
                .unwrap_or(7);
            for one in crate::problem_reports::pull_into(
                &signed.cloud,
                &out.join("home").join("reports-inbox"),
                days,
            )
            .await?
            {
                println!(
                    "{} · {} · {}\n  {}\n  {}",
                    one.sent,
                    one.mac,
                    one.from,
                    one.summary,
                    one.path.display()
                );
            }
        }
        other => return Err(format!("unknown command {other}: edit remote help")),
    }
    Ok(())
}

/// `edit-server remote <args>`: its exit code's error, said by the caller.
pub async fn main(args: Vec<String>) -> Result<(), String> {
    let asked = parse(args)?;
    if matches!(asked.command.as_str(), "help" | "--help" | "-h") {
        print!("{HELP}");
        return Ok(());
    }
    run(asked).await
}

/// A path's file name, said (tests).
pub fn shown(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_is_found_by_any_of_its_names() {
        let all = vec![
            json!({ "machine": "m-1", "name": "JJ's MacBook Pro", "hostname": "edit-m1.example.com", "email": "jj@example.com" }),
            json!({ "machine": "m-2", "name": "Kenobi", "hostname": "edit-m2.example.com", "email": "k@example.com" }),
        ];
        assert_eq!(
            field(find_device(&all, "kenobi").unwrap(), "machine"),
            "m-2"
        );
        assert_eq!(
            field(find_device(&all, "jj-s-macbook-pro").unwrap(), "machine"),
            "m-1"
        );
        assert_eq!(field(find_device(&all, "jj@").unwrap(), "machine"), "m-1");
        assert!(find_device(&all, "example")
            .unwrap_err()
            .contains("several computers"));
        assert!(find_device(&all, "nobody")
            .unwrap_err()
            .starts_with("no computer matches"));
    }

    #[test]
    fn a_crash_report_is_summed_up() {
        let report = r#"{"app_name":"Edit"}
{"exception":{"type":"EXC_CRASH","signal":"SIGABRT"},"asi":{"libsystem_c.dylib":["abort() called"]},"faultingThread":0,"threads":[{"frames":[{"symbol":"_sigtramp","imageIndex":0},{"symbol":"pthread_kill","imageIndex":0},{"symbol":"edit_server::render","imageIndex":1},{"imageOffset":4096,"imageIndex":1}]}],"usedImages":[{"name":"libsystem_platform.dylib"},{"name":"edit-window"}]}"#;
        assert_eq!(
            crash_summary(report).unwrap(),
            "EXC_CRASH SIGABRT; abort() called; at edit_server::render in edit-window < +0x1000 in edit-window"
        );
        assert_eq!(crash_summary("not a report"), None);
    }

    #[test]
    fn iso_times_read_back() {
        assert!(
            (iso_ms(&crate::jobs::iso(1_765_800_000_000)) - 1_765_800_000_000.0).abs() < 1000.0
        );
        assert_eq!(iso_ms("not a time"), 0.0);
    }

    #[test]
    fn job_logs_search_all_retained_timings_unless_given_a_range() {
        assert_eq!(log_lookback(&options(&[])), Ok(7_200_000));
        let mut args = vec!["job=1234".to_owned()];
        assert_eq!(log_lookback(&options(&args)), Ok(30 * 86_400_000));
        args.push("since=5m".to_owned());
        assert_eq!(log_lookback(&options(&args)), Ok(300_000));
        assert!(log_lookback(&options(&["since=never".to_owned()])).is_err());
    }

    #[test]
    fn flags_are_read_anywhere() {
        let asked = parse(vec![
            "restart".into(),
            "kenobi".into(),
            "--now".into(),
            "--hold".into(),
            "exports,imports".into(),
            "--home".into(),
            "/tmp/h".into(),
        ])
        .unwrap();
        assert_eq!(asked.command, "restart");
        assert_eq!(asked.rest, vec!["kenobi".to_owned()]);
        assert!(asked.now);
        assert_eq!(asked.hold.as_deref(), Some("exports,imports"));
        assert_eq!(shown(&asked.home), "/tmp/h");
        assert!(HELP.contains("devices"));
    }
}
