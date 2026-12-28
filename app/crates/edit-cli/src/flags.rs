//! A command's arguments, read as cli_client.ts `flags` reads them: `--json`, the flags (`--name value` for the
//! valued ones below, `--name=value` for any) and the rest, in order. A command refuses a flag it doesn't take
//! (`check`, #49: an unknown flag is never silently treated as "go"), and `--help`/`-h` prints its own usage.
//!
//! Why not clap: every command's parsing, usage text and refusal words are the TypeScript command's, which agents
//! and scripts already rely on (a flag anywhere, `--name=value`, `edit do <id> words with spaces`, `-` as a value,
//! each command's own `usage:` line on `--help` and before an unknown flag). clap's derive would reword all of it.

/// Flags that take a value (`--on mac`); any other takes one only as `--name=value` (cli_client.ts `VALUED`).
pub const VALUED: &[&str] = &[
    "--port",
    "--home",
    "--on",
    "--project",
    "--older-than",
    "-n",
    "--n",
    "--lines",
    "-o",
    "--out",
    "--to",
    "--channel",
    "--name",
    "--id",
    "--title",
    "--move",
    "--model",
    "--effort",
    "--kinds",
    "--since",
    "--category",
    "--area",
    "--grep",
    "--level",
    "--job",
    "--mac",
    "--effect",
    "--timeout",
    "--then",
    "--idle",
    "--poll",
    "--every",
    "--reason",
    "--note",
    "--for",
    "--settled",
    "--old",
    "--new",
    "--opacity",
    "--size",
    "--speed",
    "--file",
    "--at",
    "--range",
    "--type",
    "--max-size",
    "--drop",
    "--need",
    "--media",
    "--into",
    "--language",
    "--image",
    "--script",
];

/// Flags every command takes: where Edit is, and JSON out.
const GLOBAL: &[&str] = &["--port", "--home", "--json", "--dev"];

/// "channel" → "--channel", "h" → "-h", "--foo" stays.
pub fn named(name: &str) -> String {
    if name.starts_with('-') {
        name.to_owned()
    } else if name.chars().count() == 1 {
        format!("-{name}")
    } else {
        format!("--{name}")
    }
}

/// What a value-less flag holds: `true`, or the value it was given.
#[derive(Clone, Debug, PartialEq)]
enum Given {
    Set,
    Value(String),
}

/// The parsed arguments of one command.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub json: bool,
    pub rest: Vec<String>,
    /// Every flag name passed (`--channel`, `-h`), in order, once each.
    pub names: Vec<String>,
    given: Vec<(String, Given)>,
    /// Every value a flag was given, in order, for one that can be repeated (`--image a.png --image b.png`).
    every: Vec<(String, String)>,
}

impl Flags {
    /// Reads `args` with the valued flags above.
    pub fn parse(args: &[String]) -> Flags {
        Flags::parse_with(args, &[])
    }

    /// Reads `args`, these flags valued too (cli_wait.ts `joined` does it for wait's own).
    pub fn parse_with(args: &[String], more_valued: &[&str]) -> Flags {
        let mut out = Flags::default();
        let mut at = 0;
        while let Some(arg) = args.get(at) {
            at += 1;
            if !arg.starts_with('-') || arg == "-" {
                out.rest.push(arg.clone());
                continue;
            }
            if let Some(equals) = arg.find('=').filter(|&equals| equals > 0) {
                let (name, value) = arg.split_at(equals);
                out.put(name, Given::Value(value.get(1..).unwrap_or("").to_owned()));
            } else if (VALUED.contains(&arg.as_str()) || more_valued.contains(&arg.as_str()))
                && at < args.len()
            {
                let value = args.get(at).cloned().unwrap_or_default();
                at += 1;
                out.put(arg, Given::Value(value));
            } else {
                out.put(arg, Given::Set);
            }
        }
        out.json = out.has("json");
        out
    }

    fn put(&mut self, name: &str, value: Given) {
        if let Given::Value(text) = &value {
            self.every.push((name.to_owned(), text.clone()));
        }
        match self.given.iter_mut().find(|(one, _)| one == name) {
            Some(pair) => pair.1 = value,
            None => {
                self.given.push((name.to_owned(), value));
                self.names.push(name.to_owned());
            }
        }
    }

    /// The value of `--name` (or `-n`), when it was given one.
    pub fn get(&self, name: &str) -> Option<String> {
        let name = named(name);
        self.given
            .iter()
            .find(|(one, _)| *one == name)
            .and_then(|(_, value)| match value {
                Given::Value(text) => Some(text.clone()),
                Given::Set => None,
            })
    }

    /// Every value `--name` was given, in order.
    pub fn all(&self, name: &str) -> Vec<String> {
        let name = named(name);
        self.every
            .iter()
            .filter(|(one, _)| *one == name)
            .map(|(_, value)| value.clone())
            .collect()
    }

    /// Whether `--name` was passed, with a value or without.
    pub fn has(&self, name: &str) -> bool {
        let name = named(name);
        self.given.iter().any(|(one, _)| *one == name)
    }

    /// Fixed-arity commands reject both missing and extra arguments with their own usage.
    pub fn positionals<const N: usize>(&self, usage: &str) -> Result<&[String; N], String> {
        self.rest
            .as_slice()
            .try_into()
            .map_err(|_| usage.to_owned())
    }

    pub fn no_positionals(&self, usage: &str) -> Result<(), String> {
        self.positionals::<0>(usage).map(|_| ())
    }

    /// Whether `--help` or `-h` was passed.
    pub fn want_help(&self) -> bool {
        self.has("help") || self.has("h")
    }

    /// Refuses any flag not in `allowed` (nor a global one), with `usage` after the refusal.
    pub fn check(&self, allowed: &[&str], usage: &str) -> Result<(), String> {
        let ok: Vec<String> = GLOBAL
            .iter()
            .map(|one| (*one).to_owned())
            .chain(allowed.iter().map(|one| named(one)))
            .collect();
        let unknown: Vec<&str> = self
            .names
            .iter()
            .filter(|name| !ok.contains(name))
            .map(String::as_str)
            .collect();
        if unknown.is_empty() {
            Ok(())
        } else {
            Err(format!("unknown flag {}\n{usage}", unknown.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|one| (*one).to_owned()).collect()
    }

    #[test]
    fn arguments_count_only_positionals_and_report_the_commands_usage() {
        let args = Flags::parse(&args(&["--project", "abc", "--json", "intro"]));
        let [name] = args.positionals("usage").unwrap();
        assert_eq!(name, "intro");
        assert_eq!(args.positionals::<2>("two").unwrap_err(), "two");
        assert_eq!(args.no_positionals("none").unwrap_err(), "none");
        assert!(Flags::default().no_positionals("none").is_ok());
    }

    #[test]
    fn reads_as_the_typescript_command_does() {
        let given = Flags::parse(&args(&[
            "p1",
            "--model",
            "opus",
            "--wait",
            "do",
            "it",
            "--effort=low",
            "-",
        ]));
        assert_eq!(given.rest, args(&["p1", "do", "it", "-"]));
        assert_eq!(given.get("model").as_deref(), Some("opus"));
        assert_eq!(given.get("effort").as_deref(), Some("low"));
        assert!(given.has("wait"));
        assert_eq!(given.get("wait"), None);
        assert!(!given.json);
        assert!(given.check(&["effort", "wait", "model"], "usage").is_ok());
        assert_eq!(
            given.check(&["model"], "usage: x").unwrap_err(),
            "unknown flag --wait, --effort\nusage: x"
        );
    }

    #[test]
    fn a_repeated_flag_keeps_every_value() {
        let given = Flags::parse(&args(&["p1", "--image", "a.png", "do it", "--image=b.png"]));
        assert_eq!(given.all("image"), args(&["a.png", "b.png"]));
        assert_eq!(given.get("image").as_deref(), Some("b.png"));
        assert_eq!(given.rest, args(&["p1", "do it"]));
        assert!(given.all("model").is_empty());
    }

    #[test]
    fn a_valued_flag_last_is_set_without_a_value() {
        let given = Flags::parse(&args(&["--channel"]));
        assert!(given.has("channel"));
        assert_eq!(given.get("channel"), None);
        let help = Flags::parse(&args(&["x", "-h", "--json"]));
        assert!(help.want_help());
        assert!(help.json);
    }
}
