//! What an edit turn's own commands may reach. Codex runs a shell for the agent, and its usual sandbox only limits
//! what a command writes: left at that, `cat ~/.ssh/id_ed25519` works. So each turn gets a permission profile of its
//! own, under a name nothing in the person's config can share (a profile of the same name would be merged in, and
//! could open it again):
//! - everything on the disk is shut (`:root` deny), which also keeps a command the person's own Codex rules allow
//!   inside the sandbox instead of running it free
//! - what programs need to run (`:minimal`), Codex's own program, and on a Mac Homebrew's
//! - the project's media folder and the pictures its tools showed, to read
//! - the effects folder and a folder for the turn's temporary files, to write
//! - no network
//!
//! Codex's shell, `view_image` and `apply_patch` are all held to it. Commands never see Edit's token
//! (`EDIT_CODEX_TOKEN` is the app server's alone). Hooks, plugins and sub-agents, which would run outside it, are off.
//!
//! Every Codex Edit can drive knows profiles (0.135 on), but a company's managed settings can refuse them. Then the
//! turn runs with no shell and no `view_image` (`without_shell`): effects are still written with `apply_patch`, read
//! back with `effect_settings` and seen with `look_at_effect`. A turn that can have neither doesn't start.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

/// What a turn's commands may read, and where they keep temporary files.
#[derive(Clone, Debug)]
pub struct Files {
    /// Folders, by their real paths.
    pub read: Vec<PathBuf>,
    pub scratch: PathBuf,
}

/// Said when Codex can neither be held to the project's files nor have its shell switched off.
pub(super) const UPDATE: &str =
    "This version of Codex can't be kept to this project's files. Update Codex, then send your message again.";

/// Added to the instructions of a turn without a shell.
pub(super) const NO_SHELL: &str = "\n\nYou have no shell in this turn. Write the project's effects with `apply_patch` in your working directory, read one back with effect_settings (detail: \"source\") and check it with look_at_effect.";

/// Codex features that run something outside the turn's profile.
const OUTSIDE: [&str; 5] = [
    "hooks",
    "shell_snapshot",
    "plugins",
    "multi_agent",
    "multi_agent_v2",
];
/// What reads the disk for the agent.
const READERS: [&str; 3] = ["shell_tool", "unified_exec", "view_image"];

/// Where Homebrew keeps the programs it installs: not its settings and data beside them.
#[cfg(target_os = "macos")]
const HOMEBREW: [&str; 10] = [
    "/opt/homebrew/bin",
    "/opt/homebrew/opt",
    "/opt/homebrew/Cellar",
    "/opt/homebrew/lib",
    "/opt/homebrew/share",
    "/usr/local/bin",
    "/usr/local/opt",
    "/usr/local/Cellar",
    "/usr/local/lib",
    "/usr/local/share",
];

/// One turn's profile.
pub(super) struct Profile {
    name: String,
    config: Value,
}

impl Profile {
    /// The profile over `config` (the thread's own: Edit's MCP server on, the person's off). `programs`: Codex's own.
    pub fn new(config: &Value, files: &Files, programs: &[PathBuf]) -> Self {
        let mut bytes = [0_u8; 12];
        let _ = getrandom::fill(&mut bytes);
        let name = bytes.iter().fold("edit_".to_owned(), |mut name, byte| {
            use std::fmt::Write;
            let _ = write!(name, "{byte:02x}");
            name
        });
        let mut disk = Map::new();
        disk.insert(":root".into(), json!("deny"));
        disk.insert(":minimal".into(), json!("read"));
        disk.insert(":workspace_roots".into(), json!({ ".": "write" }));
        let mut give = |path: &Path, how: &str| {
            if path.is_absolute() && path.parent().is_some() {
                disk.insert(path.to_string_lossy().into_owned(), json!(how));
            }
        };
        #[cfg(target_os = "macos")]
        for folder in HOMEBREW {
            if Path::new(folder).is_dir() {
                give(Path::new(folder), "read");
            }
        }
        for path in programs.iter().chain(&files.read) {
            give(path, "read");
        }
        give(&files.scratch, "write");
        let config = with(
            config,
            json!({
                "default_permissions": name,
                "permissions": {
                    (name.as_str()): { "filesystem": disk, "network": { "enabled": false } },
                },
                "shell_environment_policy": {
                    "inherit": "core",
                    "set": { "TMPDIR": files.scratch },
                    "exclude": ["EDIT_*"],
                    "ignore_default_excludes": false,
                },
                "allow_login_shell": false,
                "features": off(&OUTSIDE),
            }),
        );
        Self { name, config }
    }

    pub fn config(&self) -> &Value {
        &self.config
    }

    /// Whether Codex says `thread` runs under this very profile, with no network.
    pub fn holds(&self, thread: &Value) -> bool {
        thread
            .pointer("/activePermissionProfile/id")
            .and_then(Value::as_str)
            == Some(self.name.as_str())
            && thread
                .pointer("/sandbox/networkAccess")
                .and_then(Value::as_bool)
                == Some(false)
    }
}

/// `config` for a turn with nothing that reads the disk but Edit's tools.
pub(super) fn without_shell(config: &Value) -> Value {
    let features: Vec<&str> = OUTSIDE.into_iter().chain(READERS).collect();
    with(
        config,
        json!({
            "features": off(&features),
            "sandbox_workspace_write": { "network_access": false, "writable_roots": [] },
        }),
    )
}

/// Whether Codex's `experimentalFeature/list` has all that `without_shell` switches off to stop reading: a switch it
/// doesn't know would be ignored.
pub(super) fn can_go_without(list: &Value) -> bool {
    let known: Vec<&str> = list
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|one| one.get("name").and_then(Value::as_str))
        .collect();
    READERS.iter().all(|name| known.contains(name))
}

fn off(features: &[&str]) -> Map<String, Value> {
    features
        .iter()
        .map(|name| ((*name).to_owned(), Value::Bool(false)))
        .collect()
}

fn with(config: &Value, more: Value) -> Value {
    let mut out = config.as_object().cloned().unwrap_or_default();
    if let Value::Object(more) = more {
        out.extend(more);
    }
    Value::Object(out)
}

/// The programs running as Codex: process `pid` and what it started (npm's `codex` is a script that starts the real
/// one). A command's sandbox runs Codex's own program again, inside it, so that file has to be readable there.
pub(super) fn programs(pid: Option<u32>, binary: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = pid.map(running).unwrap_or_default();
    found.extend(binary.canonicalize());
    found.sort();
    found.dedup();
    found
}

#[cfg(target_os = "linux")]
fn running(pid: u32) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut left = vec![pid];
    while let Some(pid) = left.pop() {
        if found.len() >= 16 {
            break;
        }
        found.extend(std::fs::read_link(format!("/proc/{pid}/exe")));
        left.extend(
            std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
                .unwrap_or_default()
                .split_whitespace()
                .filter_map(|one| one.parse::<u32>().ok()),
        );
    }
    found.retain(|path| path.is_file());
    found
}

#[cfg(not(target_os = "linux"))]
fn running(pid: u32) -> Vec<PathBuf> {
    let argv = ["/bin/ps", "-axo", "pid=,ppid=,comm="].map(str::to_owned);
    let Ok(done) = crate::process::run(&argv, std::time::Duration::from_secs(5)) else {
        return Vec::new();
    };
    let all: Vec<(u32, u32, PathBuf)> = done
        .stdout_text()
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim().split_once(char::is_whitespace)?;
            let (parent, program) = rest.trim().split_once(char::is_whitespace)?;
            Some((
                pid.parse().ok()?,
                parent.parse().ok()?,
                PathBuf::from(program.trim()),
            ))
        })
        .collect();
    let mut found = Vec::new();
    let mut left = vec![pid];
    while let Some(pid) = left.pop() {
        if found.len() >= 16 {
            break;
        }
        for (own, parent, program) in &all {
            if *own == pid {
                found.push(program.clone());
            } else if *parent == pid {
                left.push(*own);
            }
        }
    }
    found.retain(|path| path.is_absolute() && path.is_file());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Files {
        Files {
            read: vec![PathBuf::from("/data/media/p1")],
            scratch: PathBuf::from("/data/cache/codex-1"),
        }
    }

    #[test]
    fn a_turns_commands_reach_the_project_and_nothing_else() {
        let own =
            json!({ "mcp_servers": { "edit": { "url": "u" }, "other": { "enabled": false } } });
        let profile = Profile::new(&own, &files(), &[PathBuf::from("/opt/codex/bin/codex")]);
        let config = profile.config();
        assert_eq!(config["mcp_servers"], own["mcp_servers"]);
        assert_eq!(config["default_permissions"], profile.name.as_str());
        let given = &config["permissions"][&profile.name];
        assert_eq!(given["network"]["enabled"], false);
        let disk = &given["filesystem"];
        assert_eq!(disk[":root"], "deny");
        assert_eq!(disk[":minimal"], "read");
        assert_eq!(disk[":workspace_roots"]["."], "write");
        assert_eq!(disk["/data/media/p1"], "read");
        assert_eq!(disk["/data/cache/codex-1"], "write");
        assert_eq!(disk["/opt/codex/bin/codex"], "read");
        if cfg!(target_os = "linux") {
            assert_eq!(disk.as_object().unwrap().len(), 6);
        }
        assert_eq!(config["shell_environment_policy"]["inherit"], "core");
        assert_eq!(config["shell_environment_policy"]["exclude"][0], "EDIT_*");
        assert_eq!(config["allow_login_shell"], false);
        for feature in OUTSIDE {
            assert_eq!(config["features"][feature], false, "{feature}");
        }
        // A name a person's own profile can't have.
        assert_ne!(profile.name, Profile::new(&own, &files(), &[]).name);
        assert!(profile.name.len() > 20);
    }

    #[test]
    fn the_whole_disk_is_never_given() {
        let files = Files {
            read: vec![PathBuf::from("/"), PathBuf::from("media")],
            ..files()
        };
        let profile = Profile::new(&json!({}), &files, &[]);
        let disk = &profile.config()["permissions"][&profile.name]["filesystem"];
        assert!(disk.get("/").is_none() && disk.get("media").is_none());
    }

    #[test]
    fn only_a_thread_under_this_profile_is_held() {
        let profile = Profile::new(&json!({}), &files(), &[]);
        let thread = |id: &str, network: bool| json!({"activePermissionProfile":{"id":id},"sandbox":{"networkAccess":network}});
        assert!(profile.holds(&thread(&profile.name, false)));
        assert!(!profile.holds(&thread(&profile.name, true)));
        assert!(!profile.holds(&thread(":workspace", false)));
        assert!(!profile.holds(&json!({"sandbox":{"networkAccess":false}})));
    }

    #[test]
    fn without_a_shell_nothing_reads_the_disk() {
        let config = without_shell(&json!({ "mcp_servers": { "edit": {} } }));
        for feature in ["shell_tool", "unified_exec", "view_image", "hooks"] {
            assert_eq!(config["features"][feature], false, "{feature}");
        }
        assert_eq!(config["sandbox_workspace_write"]["network_access"], false);
        assert!(config["mcp_servers"]["edit"].is_object());
        let list = |names: &[&str]| json!({ "data": names.iter().map(|name| json!({"name":name})).collect::<Vec<_>>() });
        assert!(can_go_without(&list(&[
            "shell_tool",
            "unified_exec",
            "view_image"
        ])));
        // A Codex that can't switch pictures off would still open any on the disk.
        assert!(!can_go_without(&list(&["shell_tool", "unified_exec"])));
        assert!(!can_go_without(&json!({})));
    }

    #[test]
    fn codexs_own_program_is_found() {
        let own = programs(Some(std::process::id()), Path::new("/no/such/codex"));
        let me = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(own.contains(&me), "{own:?}");
    }

    // ── a turn's start, with a stand-in app server ──

    /// Answers as an app server does, each request kept in `log`. `kind`: what it makes of the turn's permissions.
    #[cfg(unix)]
    const STAND_IN: &str = r#"#!/usr/bin/env python3
import json, sys
KIND, LOG = "__KIND__", "__LOG__"
for line in sys.stdin:
    ask = json.loads(line)
    with open(LOG, "a") as f:
        f.write(line)
    if "id" not in ask:
        continue
    method, params = ask["method"], ask.get("params") or {}
    name = (params.get("config") or {}).get("default_permissions")
    answer = {"result": {}}
    if method == "permissionProfile/list" and KIND == "old":
        answer = {"error": {"code": -32601, "message": "no such method"}}
    elif method == "experimentalFeature/list":
        names = ["shell_tool", "unified_exec"] + ([] if KIND == "old" else ["view_image"])
        answer = {"result": {"data": [{"name": one} for one in names]}}
    elif method in ("thread/start", "thread/resume"):
        if name and KIND == "refuses":
            answer = {"error": {"code": -32600, "message": "not allowed here"}}
        else:
            held = {"id": name} if name and KIND == "holds" else None
            answer = {"result": {"thread": {"id": "t1"}, "activePermissionProfile": held, "sandbox": {"type": "workspaceWrite", "networkAccess": False}}}
    elif method == "turn/start":
        answer = {"result": {"turn": {"id": "u1"}}}
    print(json.dumps({"jsonrpc": "2.0", "id": ask["id"], **answer}), flush=True)
"#;

    /// Starts a turn against a stand-in of `kind`: how it went, and the threads it asked for.
    #[cfg(unix)]
    async fn turn(kind: &str, resume: Option<&str>) -> (Result<(), String>, Vec<Value>) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (binary, log) = (dir.path().join("codex"), dir.path().join("log"));
        let script = STAND_IN
            .replace("__KIND__", kind)
            .replace("__LOG__", &log.to_string_lossy());
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut options = super::super::Options::base(
            &binary,
            dir.path(),
            "m",
            "Be brief.",
            "http://127.0.0.1:1/mcp",
            Some("made-up-token"),
        );
        options.resume = resume.map(str::to_owned);
        options.files = Some(files());
        let session = super::super::Session::start(&options).unwrap();
        let sent = tokio::time::timeout(std::time::Duration::from_secs(30), session.send("hi"))
            .await
            .unwrap();
        let _ = session.interrupt(std::time::Duration::from_secs(1)).await;
        let asked = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|ask| {
                ask["method"]
                    .as_str()
                    .is_some_and(|method| method.starts_with("thread/"))
            })
            .collect();
        (sent, asked)
    }

    #[cfg(unix)]
    fn python() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_is_held_to_its_files_or_has_no_shell_or_doesnt_start() {
        if !python() {
            return;
        }
        let shell_off = |ask: &Value| {
            let config = &ask["params"]["config"];
            READERS.iter().all(|name| config["features"][name] == false)
                && config.get("default_permissions").is_none()
                && ask["params"]["sandbox"] == "workspace-write"
                && ask["params"]["baseInstructions"]
                    .as_str()
                    .is_some_and(|said| said.contains("no shell"))
        };
        for resume in [None, Some("t1")] {
            let (sent, asked) = turn("holds", resume).await;
            sent.unwrap();
            assert_eq!(asked.len(), 1);
            let params = &asked[0]["params"];
            // The older sandbox setting would take the profile's place.
            assert!(params.get("sandbox").is_none());
            assert!(params["config"]["default_permissions"].is_string());
            assert_eq!(params["baseInstructions"], "Be brief.");
            assert_eq!(params.get("threadId").is_some(), resume.is_some());

            // Refused (a company's managed settings): no shell instead.
            let (sent, asked) = turn("refuses", resume).await;
            sent.unwrap();
            assert_eq!(asked.len(), 2);
            assert!(shell_off(&asked[1]), "{:#}", asked[1]);
        }
        // Taken but not said to hold: a new thread without a shell; one that's open can't be changed.
        let (sent, asked) = turn("ignores", None).await;
        sent.unwrap();
        assert!(shell_off(&asked[1]), "{:#}", asked[1]);
        assert_eq!(turn("ignores", Some("t1")).await.0.unwrap_err(), UPDATE);
        // Neither to be had: no thread at all.
        let (sent, asked) = turn("old", None).await;
        assert_eq!(sent.unwrap_err(), UPDATE);
        assert!(asked.is_empty());
    }

    /// The installed Codex, held to a turn's files by this computer's own sandbox. No model is asked and nothing is
    /// signed in: run it by hand on each system after changing the profile, or when Codex changes a lot.
    /// `cargo test -p edit-server --lib the_installed_codex_keeps -- --ignored --nocapture`
    #[cfg(unix)]
    #[test]
    #[ignore = "runs the installed codex"]
    fn the_installed_codex_keeps_commands_to_the_turns_files() {
        use std::fmt::Write;
        let binary = super::super::find(None).expect("codex installed");
        // Not in the system's temporary folder, which a sandbox may treat apart.
        let base = crate::files::user_home().join(".cache");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("edit-codex-check-")
            .tempdir_in(&base)
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["codex", "media/p1/effects", "media/p2", "scratch", "home"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["media/p1/own.txt", "media/p2/theirs.txt", "home/secret.txt"] {
            std::fs::write(root.join(file), "made up").unwrap();
        }
        let effects = root.join("media/p1/effects");
        std::os::unix::fs::symlink(root.join("home/secret.txt"), effects.join("link")).unwrap();
        // The real program, as a turn finds it: `codex` may be a script that starts it.
        let mut started = std::process::Command::new(&binary)
            .args(["app-server", "--stdio"])
            .env("CODEX_HOME", root.join("codex"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let programs = programs(Some(started.id()), &binary);
        let _ = started.kill();
        let _ = started.wait();
        let files = Files {
            read: vec![root.join("media/p1")],
            scratch: root.join("scratch"),
        };
        let profile = Profile::new(&json!({}), &files, &programs);
        let mut config = format!("[permissions.{}.filesystem]\n", profile.name);
        for (path, how) in profile.config["permissions"][&profile.name]["filesystem"]
            .as_object()
            .unwrap()
        {
            let how = if how.is_object() {
                "{ \".\" = \"write\" }".to_owned()
            } else {
                how.to_string()
            };
            writeln!(config, "{} = {how}", json!(path)).unwrap();
        }
        writeln!(
            config,
            "[permissions.{}.network]\nenabled = false",
            profile.name
        )
        .unwrap();
        std::fs::write(root.join("codex/config.toml"), config).unwrap();
        let sh = |command: &str| {
            let done = std::process::Command::new(&binary)
                .args([
                    "sandbox",
                    "-P",
                    &profile.name,
                    "--",
                    "/bin/sh",
                    "-c",
                    command,
                ])
                .current_dir(&effects)
                .env("CODEX_HOME", root.join("codex"))
                .env("EDIT_ROOT", &root)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stdout).into_owned();
            eprintln!(
                "{command}\n  {:?} {said:?} {:?}",
                done.status.code(),
                String::from_utf8_lossy(&done.stderr)
            );
            (done.status.success(), said)
        };
        let at = |path: &str| root.join(path).display().to_string();
        assert_eq!(
            sh("echo hi > made.txt && cat made.txt"),
            (true, "hi\n".into())
        );
        assert!(sh(&format!("cat '{}'", at("media/p1/own.txt"))).0);
        assert!(sh(&format!("echo hi > '{}'", at("scratch/t"))).0);
        for file in ["media/p2/theirs.txt", "home/secret.txt"] {
            assert!(!sh(&format!("cat '{}'", at(file))).0, "{file}");
        }
        assert!(!sh("cat link").0);
        assert!(!sh(&format!("echo hi > '{}'", at("media/p1/own.txt"))).0);
        assert!(!sh("ls \"$HOME\"/.ssh \"$HOME\"/Documents \"$HOME\"/Desktop").0);
        assert!(!sh("curl -sS -m 5 -o /dev/null https://example.com").0);
        // Another process's environment, as Codex's own holds Edit's token.
        let mut holder = std::process::Command::new("/bin/sleep")
            .arg("60")
            .env("EDIT_CODEX_TOKEN", "made-up-token")
            .spawn()
            .unwrap();
        let pid = holder.id();
        let seen = sh(&format!(
            "{{ cat /proc/{pid}/environ; ps -E -ww -p {pid} -o command=; }} 2>/dev/null | grep -a made-up-token"
        ));
        let _ = holder.kill();
        let _ = holder.wait();
        assert!(!seen.0);
    }
}
