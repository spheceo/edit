//! Local Claude usage diagnostics (plan_use.ts). Reading Edit's tally is offline.
//! Asking the installed Claude for the meter and counting other conversations
//! on this computer are separate, explicit options. No transcript contents are
//! copied to disk, sent to a service, or included in the report.
use super::plan;
use crate::{claude, files};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{BufRead, BufReader, Read, Seek},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;
const KEEP: u64 = 8 * DAY;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reading {
    at: u64,
    five: Option<f64>,
    five_resets: Option<String>,
    week: Option<f64>,
    week_resets: Option<String>,
    split: Option<BTreeMap<String, f64>>,
}

fn reading(meter: &Value, at: u64) -> Reading {
    let split: BTreeMap<_, _> = meter
        .pointer("/seven_day_breakdown/rows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some((
                row.get("display_name")?.as_str()?.to_owned(),
                row.get("percent")?.as_f64()?,
            ))
        })
        .collect();
    let pct = |k: &str| meter.get(k)?.get("utilization")?.as_f64();
    let resets = |k: &str| meter.get(k)?.get("resets_at")?.as_str().map(str::to_owned);
    Reading {
        at,
        five: pct("five_hour"),
        five_resets: resets("five_hour"),
        week: pct("seven_day"),
        week_resets: resets("seven_day"),
        split: (!split.is_empty()).then_some(split),
    }
}

#[derive(Serialize, Deserialize, Default)]
struct History {
    readings: Vec<Reading>,
}

impl History {
    fn load(home: &Path) -> Result<Self, String> {
        match fs::read(home.join("claude-plan.json")) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|e| format!("Can't read the Claude plan history: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn keep(&mut self, home: &Path, new: Reading) -> Result<(), String> {
        self.readings
            .retain(|r| r.at > new.at.saturating_sub(KEEP) && r.at != new.at);
        self.readings.push(new);
        self.readings.sort_by_key(|r| r.at);
        files::write_atomic(
            &home.join("claude-plan.json"),
            &serde_json::to_vec(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }
}

// Use only control messages. No user message or conversation is needed.
async fn meter(binary: &Path, dir: &Path) -> Result<Option<Reading>, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut options = claude::base(binary, dir);
    options.persist_session = false;
    options.tools = Some(Vec::new());
    let session = claude::Session::start(&options).map_err(|e| e.to_string())?;
    let result = async {
        session
            .control(
                json!({"subtype":"initialize","hooks":null}),
                claude::MODELS_TIME,
            )
            .await?;
        session
            .control(
                json!({"subtype":"get_usage","skip_behaviors":true}),
                claude::MODELS_TIME,
            )
            .await
    }
    .await;
    session.close();
    let value = result?;
    if value.get("rate_limits_available").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }
    Ok(value
        .get("rate_limits")
        .filter(|v| v.is_object())
        .map(|m| reading(m, files::now_ms())))
}

fn dollars(model: &str, usage: &Value) -> f64 {
    // $ per million tokens for input, output and cache reads.
    let (input, output, read) = if model.contains("fable-5-2") || model.contains("mythos-5-2") {
        (8., 40., 0.2)
    } else if model.contains("fable") || model.contains("mythos") {
        (10., 50., 0.25)
    } else if model.contains("opus-5-5") || model.contains("opus-5-6") {
        (4., 20., 0.2)
    } else if ["opus-5", "opus-4-5", "opus-4-6", "opus-4-7", "opus-4-8"]
        .iter()
        .any(|m| model.contains(m))
    {
        (5., 25., 0.5)
    } else if model.contains("opus") {
        (15., 75., 1.5)
    } else if model.contains("sonnet-5-5") || model.contains("sonnet-5-6") {
        (2., 10., 0.1)
    } else if model.contains("sonnet-5") {
        (2., 10., 0.2)
    } else if model.contains("sonnet") {
        (3., 15., 0.3)
    } else if model.contains("haiku-5") {
        (0.1, 0.5, 0.01)
    } else if model.contains("haiku-4") {
        (1., 5., 0.1)
    } else if model.contains("haiku") {
        (0.25, 1.25, 0.03)
    } else {
        return 0.;
    };
    let n = |p: &str| {
        usage
            .pointer(p)
            .and_then(Value::as_f64)
            .unwrap_or_default()
            .max(0.)
    };
    let written = n("/cache_creation_input_tokens");
    let hour = written.min(n("/cache_creation/ephemeral_1h_input_tokens"));
    (n("/input_tokens") * input
        + n("/output_tokens") * output
        + n("/cache_read_input_tokens") * read
        + (written - hour) * input * 1.25
        + hour * input * 2.)
        / 1e6
}

// A meter reset can have a UTC offset and more than three fractional digits.
fn timestamp(text: &str) -> Option<u64> {
    let seconds = crate::remote_cli::iso_ms(text);
    if seconds <= 0. || text.get(10..11) != Some("T") {
        return None;
    }
    let suffix = text.get(19..)?;
    let mut millis = 0;
    let zone = if let Some(frac) = suffix.strip_prefix('.') {
        let rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
        for (digit, weight) in frac
            .bytes()
            .take_while(u8::is_ascii_digit)
            .zip([100, 10, 1])
        {
            millis += i64::from(digit - b'0') * weight;
        }
        rest
    } else {
        suffix
    };
    let offset = if zone == "Z" {
        0
    } else {
        let sign = match zone.get(..1)? {
            "+" => 1,
            "-" => -1,
            _ => return None,
        };
        let h = zone.get(1..3)?.parse::<i64>().ok()?;
        let m = zone.get(4..6)?.parse::<i64>().ok()?;
        if zone.len() != 6
            || zone.get(3..4) != Some(":")
            || !(0..24).contains(&h)
            || !(0..60).contains(&m)
        {
            return None;
        }
        sign * (h * 60 + m) * 60_000
    };
    u64::try_from(seconds as i64 + millis - offset).ok()
}

#[derive(Debug)]
struct Message {
    at: u64,
    source: String,
    model: String,
    usd: f64,
}

fn source(entry: &str, dir: &str, user_home: &Path) -> String {
    let app = match entry {
        "cli" => "Terminal",
        "desktop" | "claude-desktop" => "the Claude app",
        "claude-vscode" => "VS Code",
        s if s.starts_with("sdk") => "an app on the Agent SDK",
        "" => "Claude Code",
        other => other,
    };
    let cwd = Path::new(dir);
    let place = if [
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ]
    .iter()
    .any(|prefix| cwd.starts_with(prefix))
    {
        let base = cwd.file_name().and_then(|s| s.to_str()).unwrap_or("?");
        let label = base
            .rsplit_once('-')
            .filter(|(_, id)| id.len() == 6 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map_or(base, |(name, _)| name);
        format!("a temporary folder ({label})")
    } else if let Ok(rel) = cwd.strip_prefix(user_home) {
        Path::new("~").join(rel).display().to_string()
    } else if dir.is_empty() {
        "?".into()
    } else {
        dir.to_owned()
    };
    format!("{app} in {place}")
}

// Deserialize only metering fields. Ignore the body, prompt and all tool data.
#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    timestamp: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    entrypoint: String,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    uuid: Option<String>,
    message: Reply,
}
#[derive(Deserialize)]
struct Reply {
    id: Option<String>,
    model: String,
    usage: Value,
}

fn message(
    line: &[u8],
    origin: &mut Option<String>,
    user_home: &Path,
) -> Option<(String, Message)> {
    let entry: Entry = serde_json::from_slice(line).ok()?;
    if entry.kind != "assistant"
        || entry.message.model.starts_with('<')
        || !entry.message.usage.is_object()
    {
        return None;
    }
    let at = timestamp(&entry.timestamp)?;
    let id = entry.message.id.or(entry.request_id).or(entry.uuid)?;
    let usd = dollars(&entry.message.model, &entry.message.usage);
    let source = origin
        .get_or_insert_with(|| source(&entry.entrypoint, &entry.cwd, user_home))
        .clone();
    Some((
        id,
        Message {
            at,
            source,
            model: entry.message.model,
            usd,
        },
    ))
}

#[derive(Default)]
struct Cursor {
    offset: u64,
    origin: Option<String>,
}
#[derive(Default)]
struct Outside {
    files: HashMap<PathBuf, Cursor>,
    messages: HashMap<String, Message>,
}

impl Outside {
    // A half-written last line waits for the next scan. A line larger than
    // 16 MiB (typically an image) is skipped without allocating it all.
    fn read(&mut self, path: &Path, user_home: &Path, since: u64) -> std::io::Result<()> {
        let file = fs::File::open(path)?;
        let info = file.metadata()?;
        if !info.is_file()
            || info
                .modified()?
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                < u128::from(since)
        {
            return Ok(());
        }
        let cursor = self.files.entry(path.to_owned()).or_default();
        if info.len() < cursor.offset {
            *cursor = Cursor::default();
        }
        let mut reader = BufReader::new(file);
        reader.seek(std::io::SeekFrom::Start(cursor.offset))?;
        let mut line = Vec::new();
        const MAX: u64 = 16 * 1024 * 1024;
        while cursor.offset < info.len() {
            line.clear();
            let n = reader.by_ref().take(MAX).read_until(b'\n', &mut line)?;
            if line.last() != Some(&b'\n') {
                if n as u64 == MAX && reader.skip_until(b'\n')? > 0 {
                    cursor.offset = reader.stream_position()?;
                    continue;
                }
                break;
            }
            cursor.offset += n as u64;
            if let Some((id, m)) = message(&line, &mut cursor.origin, user_home) {
                if m.at >= since {
                    self.messages.insert(id, m);
                }
            }
        }
        Ok(())
    }

    fn scan(&mut self, root: &Path, home: &Path, user_home: &Path, now: u64) {
        let since = now.saturating_sub(KEEP);
        self.messages.retain(|_, m| m.at >= since);
        let slug = |path: &Path| {
            path.to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
        };
        let skip = [slug(home), slug(&user_home.join(".edit"))];
        let mut dirs = vec![(root.to_owned(), 0)];
        while let Some((dir, depth)) = dirs.pop() {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() && depth < 4 {
                    if depth == 0
                        && skip
                            .iter()
                            .any(|s| entry.file_name().to_string_lossy().starts_with(s))
                    {
                        continue;
                    }
                    dirs.push((entry.path(), depth + 1));
                } else if depth > 0
                    && kind.is_file()
                    && entry.path().extension().is_some_and(|s| s == "jsonl")
                {
                    let _ = self.read(&entry.path(), user_home, since);
                }
            }
        }
    }
}

#[derive(Serialize, Debug)]
struct Stretch {
    from: u64,
    to: u64,
    rose: f64,
    edit: f64,
    outside: f64,
}

fn stretches(home: &Path, history: &History, other: &Outside, now: u64) -> Vec<Stretch> {
    let days = plan::read_usage(home);
    let mut readings: Vec<_> = history
        .readings
        .iter()
        .filter(|r| r.at >= now.saturating_sub(KEEP) && r.at <= now)
        .collect();
    readings.sort_by_key(|r| r.at);
    readings
        .windows(2)
        .filter_map(|pair| {
            let [a, b] = pair else { return None };
            if b.at <= a.at || b.at - a.at > 2 * HOUR {
                return None;
            }
            let five = b.five?;
            let resets = |r: &Reading| r.five_resets.as_deref().and_then(timestamp);
            // Claude's stated reset time drifts slightly. Counting the entire
            // window on every reading would grossly overstate usage.
            let same = resets(a)
                .zip(resets(b))
                .is_some_and(|(a, b)| a.abs_diff(b) < 5 * 60_000);
            let rose = if same {
                (five - a.five.unwrap_or_default()).max(0.)
            } else {
                five
            };
            Some(Stretch {
                from: a.at,
                to: b.at,
                rose,
                edit: plan::interval(&days, a.at, b.at),
                outside: other
                    .messages
                    .values()
                    .filter(|m| a.at < m.at && m.at <= b.at)
                    .map(|m| m.usd)
                    .sum(),
            })
        })
        .collect()
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Attribution {
    rose: f64,
    edit: f64,
    outside: f64,
    unattributed: f64,
    unattributed_intervals: usize,
    window_usd: Option<f64>,
    intervals: usize,
}

fn attribute(timeline: &[Stretch], since: u64) -> Attribution {
    let mut summary = Attribution::default();
    let mut spent = 0.;
    for interval in timeline.iter().filter(|x| x.from >= since) {
        summary.intervals += 1;
        summary.rose += interval.rose;
        let local = interval.edit + interval.outside;
        if local < 0.01 {
            summary.unattributed += interval.rose;
            if interval.rose > 0. {
                summary.unattributed_intervals += 1;
            }
        } else {
            spent += local;
            summary.edit += interval.rose * interval.edit / local;
            summary.outside += interval.rose * interval.outside / local;
        }
    }
    let explained = summary.edit + summary.outside;
    if explained >= 5. {
        summary.window_usd = Some(spent * 100. / explained);
    }
    summary
}

#[derive(Default, Serialize)]
struct Total {
    usd: f64,
    messages: usize,
    models: BTreeMap<String, f64>,
}

fn report(home: &Path, history: &History, other: Option<&Outside>, hours: u64, now: u64) -> Value {
    let empty = Outside::default();
    let timeline = stretches(home, history, other.unwrap_or(&empty), now);
    let mut sources: BTreeMap<String, BTreeMap<String, Total>> = BTreeMap::new();
    if let Some(other) = other {
        for m in other.messages.values().filter(|m| m.at <= now) {
            let total = sources
                .entry(plan::day_of(m.at))
                .or_default()
                .entry(m.source.clone())
                .or_default();
            total.usd += m.usd;
            total.messages += 1;
            *total.models.entry(m.model.clone()).or_default() += m.usd;
        }
    }
    let from = now.saturating_sub(hours * HOUR);
    let first = plan::day_of(now.saturating_sub(7 * DAY));
    let days = plan::days_kept(home)
        .into_iter()
        .filter(|row| {
            row.get("day")
                .and_then(Value::as_str)
                .is_some_and(|day| day >= first.as_str())
        })
        .collect::<Vec<_>>();
    json!({
        "meter":history.readings.last(),
        "otherClaudeIncluded":other.is_some(),
        "last24h":attribute(&timeline,now.saturating_sub(DAY)),
        "lastWeek":attribute(&timeline,now.saturating_sub(7*DAY)),
        "days":days,
        "otherClaudeByDay":sources,
        "timeline":timeline.iter().filter(|x|x.from>=from).collect::<Vec<_>>()
    })
}

const HELP: &str =
    "edit-server usage [--hours 1..192] [--refresh | --watch] [--include-other-claude]
Show local Edit calls and saved Claude meter readings as JSON. Costs are estimates at API prices.
--refresh asks the installed Claude Code for its meter without sending a prompt.
--watch refreshes immediately and every 15 minutes until stopped.
--include-other-claude also totals usage metadata in this user's Claude transcripts by app,
working folder and model. Only local output includes this breakdown. By default, other
conversations are excluded and their share of a meter rise cannot be distinguished.";

pub async fn command(args: Vec<String>) -> Result<(), String> {
    let mut refresh = false;
    let mut watch = false;
    let mut include = false;
    let mut hours = 24;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--refresh" => refresh = true,
            "--watch" => watch = true,
            "--include-other-claude" => include = true,
            "--hours" => {
                hours = args
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|n| (1..=192).contains(n))
                    .ok_or(HELP)?
            }
            "--help" | "-h" | "help" => {
                println!("{HELP}");
                return Ok(());
            }
            _ => return Err(HELP.into()),
        }
    }
    let home = crate::config::default_home();
    let binary = if refresh || watch {
        // In this standalone command use the same stored-login choice as Edit.
        let _support = super::support::Support::open(&home);
        Some(claude::find(None).ok_or(claude::NOT_INSTALLED)?)
    } else {
        None
    };
    let mut other = include.then(Outside::default);
    loop {
        let mut history = History::load(&home)?;
        if let Some(found) = &binary {
            match meter(found, &home.join("claude-meter")).await {
                Ok(Some(r)) => history.keep(&home, r)?,
                Ok(None) => eprintln!("Claude Code has no plan meter for this account."),
                Err(_) => eprintln!(
                    "Claude Code couldn't refresh its usage meter. Showing saved readings."
                ),
            }
        }
        let now = files::now_ms();
        if let Some(outside) = &mut other {
            let user = files::user_home();
            let config = std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| user.join(".claude"));
            outside.scan(&config.join("projects"), &home, &user, now);
        }
        println!("{}", report(&home, &history, other.as_ref(), hours, now));
        if !watch {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(15 * 60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_and_cache_prices() {
        let million = 1_000_000;
        assert_eq!(
            dollars(
                "claude-opus-5-5",
                &json!({"input_tokens":million,"output_tokens":million})
            ),
            24.
        );
        assert_eq!(
            dollars(
                "claude-opus-5-5",
                &json!({"cache_creation_input_tokens":million,"cache_creation":{"ephemeral_1h_input_tokens":million}})
            ),
            8.
        );
        assert_eq!(
            dollars(
                "claude-opus-5-5",
                &json!({"cache_creation_input_tokens":million})
            ),
            5.
        );
        assert_eq!(
            dollars("claude-sonnet-5-5", &json!({"output_tokens":million})),
            10.
        );
        for (model, usd) in [
            ("claude-opus-5-6", 24.2),
            ("claude-sonnet-5-6", 12.1),
            ("claude-fable-5-2", 48.2),
        ] {
            let used = json!({"input_tokens":million,"output_tokens":million,"cache_read_input_tokens":million});
            assert!((dollars(model, &used) - usd).abs() < 1e-9, "{model}");
        }
        assert_eq!(
            dollars("claude-fable-5-1", &json!({"output_tokens":million})),
            50.
        );
        assert_eq!(dollars("unknown", &json!({"output_tokens":million})), 0.);
    }

    #[test]
    fn drift_does_not_restart_the_window_and_missing_explanations_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let mut history = History::default();
        let start = timestamp("2026-11-05T10:00:00Z").unwrap();
        assert_eq!(
            timestamp("2026-11-05T11:00:00.123456+01:00"),
            Some(start + 123)
        );
        let quarter = HOUR / 4;
        for (i, level, reset) in [
            (0, 10, "2026-11-05T15:20:00.179913+00:00"),
            (1, 20, "2026-11-05T15:20:00.070624+00:00"),
            (2, 25, "2026-11-05T15:19:59.887857+00:00"),
            (3, 30, "2026-11-05T15:20:00Z"),
            (4, 4, "2026-11-05T20:20:00Z"),
            (20, 46, "2026-11-05T20:20:00Z"),
        ] {
            let meter = json!({"five_hour":{"utilization":level,"resets_at":reset},
                "seven_day_breakdown":{"rows":[{"display_name":"Claude Code","percent":90}]}});
            history
                .keep(home, reading(&meter, start + i * quarter))
                .unwrap();
        }
        plan::record(home, "edit", 10., start + quarter, quarter, None);
        let mut other = Outside::default();
        other.messages.insert(
            "outside".into(),
            Message {
                at: start + quarter + 1,
                source: "Terminal".into(),
                model: "opus".into(),
                usd: 5.,
            },
        );
        let saved = History::load(home).unwrap();
        let timeline = stretches(home, &saved, &other, start + 5 * HOUR);
        assert_eq!(
            timeline.iter().map(|s| s.rose).collect::<Vec<_>>(),
            [10., 5., 5., 4.]
        );
        let a = attribute(&timeline, 0);
        assert_eq!(
            (a.edit, a.outside, a.unattributed, a.unattributed_intervals),
            (10., 5., 9., 2)
        );
        assert_eq!(a.window_usd, Some(100.));
        let offline = report(home, &saved, None, 24, start + 5 * HOUR);
        assert_eq!(
            offline.pointer("/meter/split/Claude Code"),
            Some(&json!(90.))
        );
        assert_eq!(offline.get("otherClaudeByDay"), Some(&json!({})));
    }

    #[test]
    fn explicitly_supplied_fixture_skips_edit_duplicate_messages_and_incomplete_lines() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let folder = projects.join("outside");
        let own = projects.join("-home-local--edit-agent");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&own).unwrap();
        let now = files::now_ms();
        let reply = |id: &str, cwd: &str| {
            json!({"type":"assistant","entrypoint":"cli","cwd":cwd,
            "timestamp":crate::jobs::iso(now),"message":{"id":id,"content":"never included",
            "usage":{"output_tokens":250_000},"model":"claude-opus-5-5"}})
            .to_string()
        };
        let first = reply("m1", "/home/local/work");
        let path = folder.join("a.jsonl");
        fs::write(
            own.join("edit.jsonl"),
            format!("{}\n", reply("edit", "/home/local/.edit")),
        )
        .unwrap();
        fs::write(
            &path,
            format!("{first}\n{first}\n{}", reply("m2", "/home/local/new")),
        )
        .unwrap();
        let mut other = Outside::default();
        let scan = |o: &mut Outside| o.scan(&projects, dir.path(), Path::new("/home/local"), now);
        scan(&mut other);
        assert_eq!(other.messages.len(), 1);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        scan(&mut other);
        assert_eq!(other.messages.len(), 2);
        assert!(other
            .messages
            .values()
            .all(|m| m.source == "Terminal in ~/work" && m.usd == 5.));
        let local = report(dir.path(), &History::default(), Some(&other), 24, now);
        assert!(!local.to_string().contains("never included"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn meter_uses_only_control_messages_with_a_local_standin() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("control-standin");
        fs::write(&tool,r#"#!/bin/sh
set -eu
for expected in initialize get_usage; do
 IFS= read -r line
 case "$line" in *control_request*"$expected"*|*"$expected"*control_request*) ;; *) exit 2 ;; esac
 id=$(printf "%s" "$line" | sed 's/^.*"request_id":"\([^"]*\)".*$/\1/')
 printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":42}}}}}\n' "$id"
done
"#).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        let read = meter(&tool, dir.path()).await.unwrap().unwrap();
        assert_eq!(read.five, Some(42.));
    }
}
