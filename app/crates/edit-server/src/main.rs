//! `edit-server serve [--port N] [--host NAME] [--home DIR | --dev] [--web DIR]`
//!
//! The installed app's home is `~/.edit` (or `EDIT_HOME`); `--dev` is
//! `~/.edit-dev`, never the installed app's. The port is 7700 unless given.

use std::path::PathBuf;
use std::process::ExitCode;

use edit_server::config::{default_home, dev_home, DEFAULT_PORT};
use edit_server::Config;

const USAGE: &str =
    "usage: edit-server serve [--port N] [--host NAME] [--home DIR | --dev] [--web DIR]";

fn parse(mut args: impl Iterator<Item = String>) -> Result<Config, String> {
    match args.next().as_deref() {
        Some("serve") => {}
        Some("--help" | "-h") | None => return Err(USAGE.to_owned()),
        Some(other) => return Err(format!("unknown command {other:?}\n{USAGE}")),
    }
    let mut config = Config::new(default_home());
    config.port = DEFAULT_PORT;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--port" => {
                config.port = value("--port")?
                    .parse()
                    .map_err(|_| format!("--port is a number\n{USAGE}"))?
            }
            "--host" => config.host = Some(value("--host")?),
            "--home" => config.home = edit_server::files::expand_home(&value("--home")?),
            "--dev" => config.home = dev_home(),
            "--web" => config.web = Some(PathBuf::from(value("--web")?)),
            "--help" | "-h" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown option {other:?}\n{USAGE}")),
        }
    }
    Ok(config)
}

fn main() -> ExitCode {
    let config = match parse(std::env::args().skip(1)) {
        Ok(config) => config,
        Err(said) => {
            eprintln!("{said}");
            return ExitCode::from(2);
        }
    };
    match edit_server::run(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("edit-server: {error}");
            ExitCode::FAILURE
        }
    }
}
