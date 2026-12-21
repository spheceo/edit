//! Edit as this machine's one server, the command's side (host.ts): host mode's login service (a launchd
//! LaunchAgent on a Mac, a `systemd --user` unit on Linux), and a server the command starts owned by the system's
//! service manager, not by the terminal or agent shell it ran in (a one-off launchd job, a transient
//! `systemd-run --user` unit), else a detached child. File names, unit names and their texts are host.ts's, so the
//! TypeScript and Rust commands see one host mode and one server per home.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::short_id::short_id;

/// The port Edit answers on unless told otherwise.
pub const DEFAULT_PORT: u16 = 7700;

/// macOS's bundle id for Edit (host.ts `BUNDLE_ID`).
const BUNDLE_ID: &str = "com.spheceo.edit";

/// The user's home folder (`os.homedir()`).
pub fn user_home() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => PathBuf::from("/"),
    }
}

/// Edit's data folder unless one is given: `~/.edit`.
pub fn default_home() -> String {
    user_home().join(".edit").to_string_lossy().into_owned()
}

/// The development data folder (`--dev`): `~/.edit-dev`, never the installed app's.
pub fn dev_home() -> String {
    user_home().join(".edit-dev").to_string_lossy().into_owned()
}

/// Which service manager a login service is under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Launchd,
    Systemd,
}

/// The login service for the Edit on a home: the default home's is plain, another home's (a test's) its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub kind: Kind,
    /// launchd's label, or systemd's unit name without `.service`.
    pub name: String,
    pub file: PathBuf,
}

pub fn service(home: &str) -> Option<Service> {
    let own = if home == default_home() {
        String::new()
    } else {
        format!("-{}", short_id(home))
    };
    if cfg!(target_os = "macos") {
        let name = format!("{BUNDLE_ID}.server{own}");
        let file = user_home()
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{name}.plist"));
        return Some(Service {
            kind: Kind::Launchd,
            name,
            file,
        });
    }
    if cfg!(target_os = "linux") {
        let name = format!("edit{own}");
        let config = match std::env::var_os("XDG_CONFIG_HOME") {
            Some(config) if !config.is_empty() => PathBuf::from(config),
            _ => user_home().join(".config"),
        };
        let file = config
            .join("systemd")
            .join("user")
            .join(format!("{name}.service"));
        return Some(Service {
            kind: Kind::Systemd,
            name,
            file,
        });
    }
    None
}

/// systemd's link enabling the unit (WantedBy=default.target), there or dangling.
fn enabled(one: &Service) -> bool {
    one.file.parent().is_some_and(|dir| {
        std::fs::symlink_metadata(
            dir.join("default.target.wants")
                .join(format!("{}.service", one.name)),
        )
        .is_ok()
    })
}

/// Whether host mode is on for `home`: its service file there and, on Linux, enabled (#99).
pub fn host_on(home: &str) -> bool {
    match service(home) {
        Some(one) if one.file.exists() => one.kind != Kind::Systemd || enabled(&one),
        _ => false,
    }
}

/// A unit file of host mode's name that isn't enabled, so not host mode (#99): its path, or None.
pub fn stale_unit(home: &str) -> Option<String> {
    let one = service(home)?;
    (one.kind == Kind::Systemd && one.file.exists() && !enabled(&one))
        .then(|| one.file.to_string_lossy().into_owned())
}

/// Runs a command to its end: its exit code and its output, both streams.
pub fn run(command: &[String]) -> (i32, String) {
    let Some((program, args)) = command.split_first() else {
        return (-1, String::new());
    };
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
    {
        Ok(done) => {
            let mut said = String::from_utf8_lossy(&done.stdout).into_owned();
            said.push_str(&String::from_utf8_lossy(&done.stderr));
            (done.status.code().unwrap_or(-1), said.trim().to_owned())
        }
        Err(error) => (-1, error.to_string()),
    }
}

fn run_words(words: &[&str]) -> (i32, String) {
    run(&words
        .iter()
        .map(|one| (*one).to_owned())
        .collect::<Vec<_>>())
}

fn must(words: &[&str]) -> Result<String, String> {
    let (code, said) = run_words(words);
    if code == 0 {
        Ok(said)
    } else {
        Err(format!(
            "{}: {}",
            words.join(" "),
            if said.is_empty() {
                format!("exit {code}")
            } else {
                said
            }
        ))
    }
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and can't fail.
    unsafe { libc::getuid() }
}

/// A Mac reached over SSH can have a user domain without a desktop login. Prefer
/// the desktop when present, but keep managing a background job after a later login.
/// Return both the domain and whether the job is already registered there.
fn launch_target(name: &str) -> (String, bool) {
    let exists = |target: &str| {
        Command::new("launchctl")
            .args(["print", target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    let gui = format!("gui/{}", uid());
    let user = format!("user/{}", uid());
    let desktop = exists(&gui);
    if desktop && exists(&format!("{gui}/{name}")) {
        return (gui, true);
    }
    let loaded = exists(&format!("{user}/{name}"));
    if desktop && !loaded {
        (gui, false)
    } else {
        (user, loaded)
    }
}

fn launch_domain(name: &str) -> String {
    launch_target(name).0
}

/// A failed replacement can leave a plist on disk with no job in either domain.
/// Re-running login should retry registration without restarting a healthy host.
pub fn host_registered(home: &str) -> bool {
    service(home).is_some_and(|one| {
        one.file.exists()
            && match one.kind {
                Kind::Launchd => launch_target(&one.name).1,
                Kind::Systemd => enabled(&one),
            }
    })
}

fn launch_job(name: &str) -> String {
    format!("{}/{name}", launch_domain(name))
}

fn user_name() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default()
}

/// The server program (MIGRATION.md S10): `edit-server`, or the window's binary, which serves too (`edit-window
/// serve`). Found beside this `edit` (a release's folder, a cargo target), in Edit.app (`Contents/MacOS/edit-window`
/// from `Contents/Resources/edit`), else on PATH: an `edit-server`, or another `edit` (an older, Bun, Edit's).
/// It takes `serve`, `update`, `cloud`, `support` and `launcher`. None when there's none.
pub fn server_binary() -> Option<PathBuf> {
    let me = std::env::current_exe()
        .ok()
        .and_then(|path| path.canonicalize().ok());
    if let Some(dir) = me.as_deref().and_then(Path::parent) {
        for name in ["edit-server", "edit-window"] {
            let beside = dir.join(name);
            if beside.is_file() {
                return Some(beside);
            }
        }
        if let Some(window) = bundle_window(dir) {
            return Some(window);
        }
    }
    let path = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if let Some(server) = dirs
        .iter()
        .map(|dir| dir.join("edit-server"))
        .find(|one| one.is_file())
    {
        return Some(server);
    }
    dirs.iter().map(|dir| dir.join("edit")).find(|candidate| {
        candidate
            .canonicalize()
            .is_ok_and(|real| real.is_file() && Some(&real) != me.as_ref())
    })
}

/// Edit.app's window binary, from its `Contents/Resources` folder.
fn bundle_window(resources: &Path) -> Option<PathBuf> {
    if resources.file_name()? != "Resources" {
        return None;
    }
    let window = resources.parent()?.join("MacOS").join("edit-window");
    window.is_file().then_some(window)
}

/// The window's binary (`edit app` on a Mac): beside this `edit`, else Edit.app's.
pub fn window_binary() -> Option<PathBuf> {
    let me = std::env::current_exe().ok()?.canonicalize().ok()?;
    let dir = me.parent()?;
    let beside = dir.join("edit-window");
    if beside.is_file() {
        return Some(beside);
    }
    bundle_window(dir)
}

/// The server program a start runs, with its arguments up to `serve`.
pub fn server_program() -> Option<Vec<String>> {
    let program = server_binary()?;
    Some(vec![
        program.to_string_lossy().into_owned(),
        "serve".to_owned(),
    ])
}

/// The arguments that serve `home` on `port`, after the program's `serve`.
pub fn serve_args(home: &str, port: u16) -> Vec<String> {
    let mut args = Vec::new();
    if home != default_home() {
        args.extend(["--home".to_owned(), home.to_owned()]);
    }
    if port != DEFAULT_PORT {
        args.extend(["--port".to_owned(), port.to_string()]);
    }
    args
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The LaunchAgent: at login, again after a crash (not after a clean stop). `once`: started when loaded, never again.
pub fn plist_text(
    name: &str,
    args: &[String],
    log: &str,
    bundled: bool,
    once: bool,
    env: &[(String, String)],
) -> String {
    let strings = args
        .iter()
        .map(|value| format!("\t\t<string>{}</string>", xml(value)))
        .collect::<Vec<_>>()
        .join("\n");
    let vars = env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .chain(std::iter::once(("EDIT_ADOPT_SHELL_ENV", "1")))
        .map(|(key, value)| {
            format!(
                "\t\t<key>{}</key>\n\t\t<string>{}</string>",
                xml(key),
                xml(value)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let keep = if once {
        ""
    } else {
        "\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\t<key>ThrottleInterval</key>\n\t<integer>10</integer>\n"
    };
    let bundle = if bundled {
        format!("\t<key>AssociatedBundleIdentifiers</key>\n\t<string>{BUNDLE_ID}</string>\n")
    } else {
        String::new()
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{}</string>\n\t<key>ProgramArguments</key>\n\t<array>\n{strings}\n\t</array>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n{vars}\n\t</dict>\n\t<key>LimitLoadToSessionType</key>\n\t<array>\n\t\t<string>Aqua</string>\n\t\t<string>Background</string>\n\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n{keep}\t<key>ProcessType</key>\n\t<string>Interactive</string>\n\t<key>StandardOutPath</key>\n\t<string>{log}</string>\n\t<key>StandardErrorPath</key>\n\t<string>{log}</string>\n{bundle}</dict>\n</plist>\n",
        xml(name),
        log = xml(log),
    )
}

/// The systemd user unit: started with the user's manager (at boot, with lingering), again after a crash.
pub fn unit_text(args: &[String], log: &str) -> String {
    let quoted = args
        .iter()
        .map(|arg| {
            if arg
                .chars()
                .any(|one| one.is_whitespace() || "\"'\\$%".contains(one))
            {
                format!(
                    "\"{}\"",
                    arg.replace('\\', "\\\\")
                        .replace('"', "\\\"")
                        .replace('%', "%%")
                )
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "[Unit]\nDescription=Edit's server\nAfter=network-online.target\n\n[Service]\nExecStart={quoted}\nEnvironment=EDIT_ADOPT_SHELL_ENV=1\nRestart=on-failure\nRestartSec=5\n# A stop asked for (SIGINT, SIGTERM: Edit quits with 130, 143) isn't a failure to restart after.\nSuccessExitStatus=130 143\nTimeoutStopSec=20\nStandardOutput=append:{log}\nStandardError=append:{log}\n\n[Install]\nWantedBy=default.target\n"
    )
}

/// The full command a login service runs: the server program, `--service`, and where.
fn service_command(home: &str, port: u16) -> Result<Vec<String>, String> {
    let mut command = server_program().ok_or_else(no_server)?;
    command.push("--service".to_owned());
    command.extend(serve_args(home, port));
    Ok(command)
}

/// Why nothing can be started.
pub fn no_server() -> String {
    "there's no Edit server here: build edit-server beside this edit (cargo build -p edit-server -p edit-cli), or install Edit".to_owned()
}

/// Turns host mode on: the service written and loaded. Answers a note to show, or None.
pub fn enable_host(home: &str, port: u16) -> Result<Option<String>, String> {
    let one = service(home).ok_or("host mode is for a Mac or Linux")?;
    let logs = Path::new(home).join("logs");
    let log = logs.join("service.log").to_string_lossy().into_owned();
    std::fs::create_dir_all(&logs).map_err(|error| error.to_string())?;
    if let Some(dir) = one.file.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let args = service_command(home, port)?;
    if one.kind == Kind::Launchd {
        let bundled = args
            .first()
            .is_some_and(|program| program.contains(".app/"));
        let installing = !one.file.exists();
        std::fs::write(
            &one.file,
            plist_text(&one.name, &args, &log, bundled, false, &[]),
        )
        .map_err(|error| error.to_string())?;
        let domain = launch_domain(&one.name);
        run_words(&["launchctl", "bootout", &format!("{domain}/{}", one.name)]);
        if let Err(error) = must(&[
            "launchctl",
            "bootstrap",
            &domain,
            &one.file.to_string_lossy(),
        ]) {
            // Undo a new installation, but keep an existing configuration available to retry.
            if installing {
                let _ = std::fs::remove_file(&one.file);
            }
            return Err(error);
        }
        return Ok(None);
    }
    std::fs::write(&one.file, unit_text(&args, &log)).map_err(|error| error.to_string())?;
    must(&["systemctl", "--user", "daemon-reload"])?;
    must(&[
        "systemctl",
        "--user",
        "enable",
        "--now",
        &format!("{}.service", one.name),
    ])?;
    let user = user_name();
    let (linger, _) = run_words(&["loginctl", "enable-linger", &user]);
    Ok((linger != 0).then(|| format!("Edit starts when {user} logs in; to start it at boot too: sudo loginctl enable-linger {user}")))
}

/// Turns host mode off: the service unloaded (which stops it) and removed.
pub fn disable_host(home: &str) {
    let Some(one) = service(home) else { return };
    if one.kind == Kind::Launchd {
        run_words(&["launchctl", "bootout", &launch_job(&one.name)]);
        let _ = std::fs::remove_file(&one.file);
        return;
    }
    run_words(&[
        "systemctl",
        "--user",
        "disable",
        "--now",
        &format!("{}.service", one.name),
    ]);
    let _ = std::fs::remove_file(&one.file);
    run_words(&["systemctl", "--user", "daemon-reload"]);
}

/// Starts the login service now (host mode on, nothing serving). False when it couldn't be asked to.
pub fn start_service(home: &str) -> bool {
    let Some(one) = service(home) else {
        return false;
    };
    if !host_on(home) {
        return false;
    }
    if one.kind == Kind::Launchd {
        let domain = launch_domain(&one.name);
        return run_words(&["launchctl", "kickstart", &format!("{domain}/{}", one.name)]).0 == 0
            || run_words(&[
                "launchctl",
                "bootstrap",
                &domain,
                &one.file.to_string_lossy(),
            ])
            .0 == 0;
    }
    run_words(&[
        "systemctl",
        "--user",
        "start",
        &format!("{}.service", one.name),
    ])
    .0 == 0
}

/// Restart only the service manager job that owns the server we found.
/// Another home or a foreground server can be running at the same time.
pub fn restart_service(home: &str, expected: Option<i32>) -> bool {
    let Some(pid) = expected.filter(|pid| *pid > 1) else {
        return false;
    };
    let Some(one) = service(home) else {
        return false;
    };
    if one.kind == Kind::Launchd {
        for name in [Some(one.name), once_name(home)].into_iter().flatten() {
            for domain in ["gui", "user"] {
                let job = format!("{domain}/{}/{name}", uid());
                let (code, info) = run_words(&["launchctl", "print", &job]);
                if code == 0 && manager_pid(&info, true) == Some(pid) {
                    return run_words(&["launchctl", "kickstart", "-k", &job]).0 == 0;
                }
            }
        }
        return false;
    }
    if !host_on(home) {
        return false;
    }
    let unit = format!("{}.service", one.name);
    let (code, info) = run_words(&[
        "systemctl",
        "--user",
        "show",
        "--property=MainPID",
        "--value",
        &unit,
    ]);
    code == 0
        && manager_pid(&info, false) == Some(pid)
        && run_words(&["systemctl", "--user", "restart", &unit]).0 == 0
}

fn manager_pid(info: &str, launchd: bool) -> Option<i32> {
    let value = if launchd {
        info.lines()
            .find_map(|line| line.trim().strip_prefix("pid = "))?
    } else {
        info.trim()
    };
    value.parse().ok().filter(|pid| *pid > 1)
}

/// Stops the login service's server through its manager, for a server too busy to be asked.
pub fn stop_service(home: &str) -> bool {
    let Some(one) = service(home) else {
        return false;
    };
    if !one.file.exists() {
        return false;
    }
    if one.kind == Kind::Launchd {
        return run_words(&["launchctl", "bootout", &launch_job(&one.name)]).0 == 0;
    }
    run_words(&[
        "systemctl",
        "--user",
        "stop",
        &format!("{}.service", one.name),
    ])
    .0 == 0
}

/// What a server `edit` starts is given of the caller's environment: its `EDIT_*` settings, and its display on Linux.
pub fn passed_env() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::env::vars()
        .filter(|(key, value)| {
            !value.is_empty() && !value.contains('\n') && key != "EDIT_ADOPT_SHELL_ENV"
        })
        .filter(|(key, _)| {
            key.starts_with("EDIT_")
                || ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY"].contains(&key.as_str())
        })
        .collect();
    out.sort();
    out
}

/// `env` as a systemd EnvironmentFile: each value double-quoted, what's special inside quotes escaped.
pub fn env_file_text(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(key, value)| {
            let escaped: String = value
                .chars()
                .flat_map(|one| {
                    if "\\\"`$".contains(one) {
                        vec!['\\', one]
                    } else {
                        vec![one]
                    }
                })
                .collect();
            format!("{key}=\"{escaped}\"\n")
        })
        .collect()
}

/// The transient unit or job `start_once` starts the server of `home` as.
pub fn once_name(home: &str) -> Option<String> {
    let one = service(home)?;
    Some(if one.kind == Kind::Launchd {
        format!("{}.once", one.name)
    } else {
        format!("{}-once", one.name)
    })
}

#[cfg(unix)]
fn private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn private(_path: &Path) {}

/// Starts the server as a job of the service manager's own, once: a launchd job on a Mac, a transient systemd user
/// unit on Linux. False when there's no manager to ask or it refused.
pub fn start_once(home: &str, port: u16, log: &str, program: &[String]) -> bool {
    let (Some(one), Some(name)) = (service(home), once_name(home)) else {
        return false;
    };
    let mut args = program.to_vec();
    args.extend(serve_args(home, port));
    let dir = Path::new(home).join(if one.kind == Kind::Launchd {
        "launchd"
    } else {
        "systemd"
    });
    let file = dir.join(if one.kind == Kind::Launchd {
        format!("{name}.plist")
    } else {
        format!("{name}.env")
    });
    let env = passed_env();
    let text = if one.kind == Kind::Launchd {
        plist_text(&name, &args, log, false, true, &env)
    } else {
        let mut with = env.clone();
        with.push(("EDIT_ADOPT_SHELL_ENV".to_owned(), "1".to_owned()));
        env_file_text(&with)
    };
    if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&file, text).is_err() {
        return false;
    }
    private(&file);
    let file = file.to_string_lossy().into_owned();
    if one.kind == Kind::Launchd {
        let domain = launch_domain(&name);
        run_words(&["launchctl", "bootout", &format!("{domain}/{name}")]);
        return run_words(&["launchctl", "bootstrap", &domain, &file]).0 == 0;
    }
    run_words(&[
        "systemctl",
        "--user",
        "reset-failed",
        &format!("{name}.service"),
    ]);
    let mut unit: Vec<String> = [
        "systemd-run",
        "--user",
        "--quiet",
        "--collect",
        "--same-dir",
        &format!("--unit={name}"),
        &format!("--property=EnvironmentFile={file}"),
        &format!("--property=StandardOutput=append:{log}"),
        &format!("--property=StandardError=append:{log}"),
        "--property=KillMode=mixed",
        "--property=TimeoutStopSec=20",
        "--property=SuccessExitStatus=130 143",
    ]
    .iter()
    .map(|one| (*one).to_owned())
    .collect();
    unit.extend(args);
    run(&unit).0 == 0
}

/// Unloads the one-off job a server `edit` started ran as, once that server has stopped.
pub fn end_once(home: &str) {
    let (Some(one), Some(name)) = (service(home), once_name(home)) else {
        return;
    };
    if one.kind == Kind::Launchd {
        run_words(&["launchctl", "bootout", &launch_job(&name)]);
    } else {
        run_words(&["systemctl", "--user", "stop", &format!("{name}.service")]);
    }
}

/// `edit status`'s words for how the running server was started (host.ts `startedWords`).
pub fn started_words(started: &crate::json::J) -> String {
    let unit = started
        .get("unit")
        .str()
        .map(|unit| format!(" ({unit})"))
        .unwrap_or_default();
    match started.get("how").text() {
        "service" => format!("serving as its login service{unit}"),
        "start" => format!("started by edit start{unit}"),
        "app" => "inside Edit's window (edit app)".to_owned(),
        "serve" => "edit serve in a terminal".to_owned(),
        _ => format!(
            "edit serve under {}, not host mode's service",
            started.get("unit").text()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_manager_pid_must_identify_a_single_live_job() {
        assert_eq!(manager_pid("0", false), None);
        assert_eq!(manager_pid("123\n", false), Some(123));
        assert_eq!(manager_pid("123\n456", false), None);
        assert_eq!(manager_pid("old pid = 123\n\tpid = 456", true), Some(456));
        assert_eq!(manager_pid("old pid = 123", true), None);
    }
    #[test]
    fn a_test_home_has_its_own_service() {
        let own = service("/tmp/some-home").unwrap();
        assert!(own.name.ends_with(&short_id("/tmp/some-home")));
        let plain = service(&default_home()).unwrap();
        assert!(!plain.name.contains('-') || plain.name.starts_with(BUNDLE_ID));
        assert_eq!(
            serve_args(&default_home(), DEFAULT_PORT),
            Vec::<String>::new()
        );
        assert_eq!(
            serve_args("/x", 7710),
            vec!["--home", "/x", "--port", "7710"]
        );
    }

    #[test]
    fn unit_and_env_texts_quote_as_host_ts_does() {
        let text = unit_text(
            &[
                "/bin/edit".to_owned(),
                "serve".to_owned(),
                "--home".to_owned(),
                "/a b".to_owned(),
            ],
            "/l",
        );
        assert!(text.contains("ExecStart=/bin/edit serve --home \"/a b\"\n"));
        assert_eq!(
            env_file_text(&[("EDIT_X".to_owned(), "a\"$b".to_owned())]),
            "EDIT_X=\"a\\\"\\$b\"\n"
        );
    }
}
