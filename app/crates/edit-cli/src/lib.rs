//! The `edit` command in Rust (MIGRATION.md, S9): this machine's one Edit server driven from a shell, with the
//! TypeScript command's (apps/server/src/cli.ts and its `cli_*.ts`) flags, usage lines, tables, words, JSON and exit
//! codes. It never serves anything itself: `client` finds the Edit running (its `logs/running.json` mark, its
//! port, its token) and calls it. Only the commands that ask Edit to do something start one when none runs
//! (`dispatch::starts_server`); the ones that only read never do. `--help` on any command prints its usage and
//! exits 0 before anything is called.
//!
//! The server program's commands (S10, commands/program.rs): `serve` becomes the server program (`edit-server`, or
//! the window's binary, which serves too: host.rs `server_binary`); `cloud`, `support` and `launcher` are handed to
//! it whole; `update` has it install, then restarts the running Edit from here; `app` opens the window (a Mac's
//! binary with the server inside, Linux's Chrome app window). This command links no engine, GPU or TLS.
//!
//! What isn't here yet, and why: a standalone file's `clean` needs edit-native's decoders (the project path is
//! here, through the server); `remote` is a script of its own; `stills --grid` needs frame_compare's contact sheet.
//! Each says so and exits 2 rather than half-working.
//! `logs --job|--mac`, `timeline` and `timings` read through the running server (trace_read is edit-server's,
//! which links the engine). The render farm is retired: `tasks`/`task`, and `--on`/`--anywhere` on frames, clip and
//! thumb, are gone (`clean`'s are the server's to take or refuse).

/// Match help before validation or any network request. Usage may depend
/// on the subcommand and should only be built when the person asks.
macro_rules! show_help {
    ($given:expr, $usage:expr $(,)?) => {
        if $given.want_help() {
            $crate::out($usage);
            return Ok(());
        }
    };
}

/// Evaluate only the selected output. Some commands build large tables or
/// fetch display names for text, while JSON can use the server response as is.
macro_rules! say {
    ($json:expr, $value:expr, $text:expr $(,)?) => {
        say!($json, $value, $text, pretty)
    };
    ($json:expr, $value:expr, $text:expr, $format:ident $(,)?) => {
        if $json {
            $crate::out(&$value.$format());
        } else {
            $crate::out(&$text);
        }
    };
}

pub mod client;
pub mod commands;
use edit_formats::dates;
pub mod dispatch;
pub mod events;
pub mod flags;
pub mod help;
pub mod host;
pub mod json;
pub mod short_id;
pub mod table;
pub mod wait;
pub mod words;

use std::io::Write;

/// A command that couldn't do what it was asked: its words for stderr (after `edit: `) and its exit code.
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub message: String,
    pub code: i32,
    /// The HTTP status of a server's refusal (cli_client.ts `Answered`), when it was one.
    pub status: Option<u16>,
}

impl Fail {
    /// A failure with exit code 2, as cli.ts `fail` exits.
    pub fn new(message: impl Into<String>) -> Self {
        Fail {
            message: message.into(),
            code: 2,
            status: None,
        }
    }

    /// A failure with its own exit code.
    pub fn code(code: i32, message: impl Into<String>) -> Self {
        Fail::new(message).with_code(code)
    }

    /// An exit with nothing more to say (what to say was said).
    pub fn silent(code: i32) -> Self {
        Fail::code(code, String::new())
    }

    /// The server's refusal, in its words.
    pub fn answered(message: impl Into<String>, status: u16) -> Self {
        Fail {
            status: Some(status),
            ..Fail::new(message)
        }
    }

    /// Commands that report errors as exit 1 keep a wait's explicit, silent exit code.
    pub(crate) fn command_error(self) -> Self {
        if self.message.is_empty() {
            self
        } else {
            self.with_code(1)
        }
    }

    /// The same failure, exiting with `code`.
    pub fn with_code(mut self, code: i32) -> Self {
        self.code = code;
        self
    }
}

impl From<String> for Fail {
    fn from(message: String) -> Self {
        Fail::new(message)
    }
}

impl From<&str> for Fail {
    fn from(message: &str) -> Self {
        Fail::new(message)
    }
}

pub type Res<T> = Result<T, Fail>;

/// A line on stdout (`console.log`). A closed pipe ends the command quietly (main restores SIGPIPE's default).
pub fn out(text: &str) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{text}");
    let _ = lock.flush();
}

/// A line on stderr (`console.error`).
pub fn err(text: &str) {
    let stderr = std::io::stderr();
    let mut lock = stderr.lock();
    let _ = writeln!(lock, "{text}");
}

/// Text on stderr as it is (`process.stderr.write`).
pub fn err_raw(text: &str) {
    let stderr = std::io::stderr();
    let mut lock = stderr.lock();
    let _ = lock.write_all(text.as_bytes());
    let _ = lock.flush();
}
