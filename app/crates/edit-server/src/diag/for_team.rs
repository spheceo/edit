//! What of the log and the reports leaves this computer (`for_team`): what Edit was doing, and nothing about the rest
//! of the computer or its person. Every outbound point goes through it: the log's and timings' chunks, the note of a
//! run that stopped, crash reports, the latest report and problem reports, diagnostics and logs asked for over the
//! tunnel, and what bots are told. What's written here (`edit.log`, `edit logs`) keeps its real paths: a person
//! fixing something on their own computer needs them.
//!
//! - Everything `scrub` takes out (web addresses, emails), and any other scheme's address, JSON's `https:\/\/` too.
//! - Secrets (`secrets`): authorization headers, cookies, tokens, keys, `password=…`.
//! - Paths: Edit's own stay readable: its home (`~/.edit/…`), its exports, Edit.app, a crate's source in a
//!   backtrace. Any other is `[path]` with its extension (`[path].mp4`), whatever computer it's from (macOS, Linux,
//!   Windows, WSL): no user, folder, file or volume name. A path with spaces ends where its file name does, as far as
//!   the words tell; past that it takes a word too many rather than leave part of a name.
//! - A line of JSON (timings) stays JSON: only inside its strings.
//!
//! The ids of jobs, projects and scripts stay: they're how the team finds the work.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

type Pattern = LazyLock<Option<Regex>>;

fn pattern(text: &str) -> Option<Regex> {
    // Each is this file's own, read by its tests.
    Regex::new(text).ok()
}

/// Edit's own folders on this computer, by where they are.
#[derive(Clone, Debug, Default)]
pub struct Places {
    /// Edit's home (`~/.edit`, or the one it was started with).
    home: Option<String>,
    /// The exports folder the person chose.
    exports: Option<String>,
}

impl Places {
    pub fn new(home: Option<&Path>, exports: Option<&str>) -> Self {
        let own = |path: &str| {
            let path = path.trim_end_matches('/').to_owned();
            (path.len() > 1).then_some(path)
        };
        Self {
            home: home.and_then(|home| own(&home.to_string_lossy())),
            exports: exports.and_then(own),
        }
    }

    fn here() -> Self {
        let home: Option<PathBuf> = super::log_path()
            .and_then(|log| log.parent().and_then(Path::parent).map(Path::to_path_buf));
        let exports = home
            .as_deref()
            .and_then(crate::export_folder::saved_export_folder);
        Self::new(home.as_deref(), exports.as_deref())
    }
}

/// `text` as it may leave this computer. Many lines at once: a chunk of the log is a call.
pub fn for_team(text: &str) -> String {
    for_team_at(text, &Places::here())
}

/// `for_team` with Edit's folders given.
pub fn for_team_at(text: &str, places: &Places) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, line) in text.split('\n').enumerate() {
        if at > 0 {
            out.push('\n');
        }
        match json_line(line, places) {
            Some(json) => out.push_str(&json),
            None => out.push_str(&plain(line, places)),
        }
    }
    out
}

/// A JSON value's strings as `for_team` leaves them: its numbers, its names and its shape stay.
pub fn value_for_team(value: serde_json::Value) -> serde_json::Value {
    let places = Places::here();
    let mut value = value;
    clean_value(&mut value, &places);
    value
}

fn clean_value(value: &mut serde_json::Value, places: &Places) {
    use serde_json::Value;
    match value {
        Value::String(text) => *text = for_team_at(text, places),
        Value::Array(items) => items.iter_mut().for_each(|one| clean_value(one, places)),
        Value::Object(map) => {
            for (name, one) in map.iter_mut() {
                if one.is_string() && secret_name(name) {
                    *one = Value::String(HIDDEN.to_owned());
                } else {
                    clean_value(one, places);
                }
            }
        }
        _ => {}
    }
}

fn plain<'a>(line: &'a str, places: &Places) -> Cow<'a, str> {
    let has = |byte: u8| line.as_bytes().contains(&byte);
    let slashed = has(b'/') || has(b'\\');
    let mut out = Cow::Borrowed(line);
    if slashed || has(b'@') {
        out = Cow::Owned(super::scrub(&out));
    }
    if slashed {
        out = replaced(out, &ADDRESS, "<url>");
    }
    out = secrets_in(out);
    if slashed {
        out = Cow::Owned(paths(&out, places));
    }
    earlier_builds(out)
}

fn replaced<'a>(text: Cow<'a, str>, pattern: &Pattern, with: &str) -> Cow<'a, str> {
    let Some(pattern) = pattern.as_ref() else {
        return text;
    };
    if !pattern.is_match(&text) {
        return text;
    }
    Cow::Owned(pattern.replace_all(&text, with).into_owned())
}

/// An address of any scheme, as it is or as JSON may write it (`https:\/\/…`).
static ADDRESS: Pattern =
    LazyLock::new(|| pattern(r#"(?i)\b[a-z][a-z0-9+.-]{1,30}:(?:\\?/){2}(?:[^\s'"<>\\]|\\/)+"#));

// ── What builds before Dec 23 wrote in the log, still in what a report's tail and an unsent chunk carry ──

static BIGGEST: Pattern = LazyLock::new(|| pattern(r"; the biggest on the machine: .*$"));
static WINDOW_USED: Pattern = LazyLock::new(|| pattern(r"the window was used \d+ min ago"));
static IN_USE: Pattern = LazyLock::new(|| pattern(r"\bin use \(idle \d+ of \d+ minutes\)"));

fn earlier_builds(line: Cow<'_, str>) -> Cow<'_, str> {
    let mut out = line;
    if out.contains("the biggest on the machine") {
        out = replaced(out, &BIGGEST, "");
    }
    if out.contains("window was used") {
        out = replaced(out, &WINDOW_USED, "Edit is in use");
    }
    if out.contains("in use (idle") {
        out = replaced(out, &IN_USE, "Edit is in use");
    }
    out
}

// ── Secrets ──

const HIDDEN: &str = "[redacted]";

static SECRET_NAME: Pattern = LazyLock::new(|| {
    pattern(
        r"(?i)authorization|token|password|cookie|secret|credential|api.?key|auth.?url|device.?code",
    )
});

/// Whether a field called `name` holds a secret (commands.rs `redact_support` too).
pub fn secret_name(name: &str) -> bool {
    SECRET_NAME.as_ref().is_some_and(|re| re.is_match(name))
}

/// Something a secret rule below could be about: most lines have none, and only this is looked for in them.
static SECRET_HINT: Pattern = LazyLock::new(|| {
    pattern(
        r"(?i:authorization|bearer|basic |cookie|token|secret|passw|pwd|api[_ -]?key|private[_ -]?key|access[_ -]?key|credential|signature|session)|eyJ|sk-|gh[opsu]_|github_pat_|whsec_|xox[a-z]-|AKIA|AIza|ya29\.",
    )
});

static SECRETS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r"(?i)\b(authorization|proxy-authorization|cookie|set-cookie)\s*:\s*[^\r\n]+",
            "$1: [redacted]",
        ),
        (r#"(?i)\bBearer\s+[^\s,;"'\\]+"#, "Bearer [redacted]"),
        (r"\b(?i:Basic)\s+[A-Za-z0-9+/_-]{12,}={0,2}", "Basic [redacted]"),
        (
            r"\beyJ[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_-]+){1,4}",
            HIDDEN,
        ),
        (
            r"\b(?:sk-ant-|sk-proj-|sk-|gh[opsu]_|github_pat_|whsec_|xox[a-z]-|AKIA|AIza|ya29\.)[A-Za-z0-9_.-]{10,}",
            HIDDEN,
        ),
        // `name=value`, `"name": "value"`: any name that ends as a secret's does.
        (
            r#"(?i)([\w-]*(?:token|secret|passw(?:or)?d|pwd|api[_ -]?key|private[_ -]?key|access[_ -]?key|cookie|credentials?|signature|session[_ -]?id)\\?["']?(?:\s*=\s*|\s*:\s*\\?["']))(?:\\?"[^"]*"|'[^']*'|[^\s,;&"'\\]+)"#,
            "${1}[redacted]",
        ),
        // `name: value` said in words: at once for what can only be a secret; `token: it expired` is a sentence.
        (
            r#"(?i)\b((?:access[_ -]?token|refresh[_ -]?token|api[_ -]?key|password|secret|cookie)["']?\s*:\s*)(?:"[^"]*"|'[^']*'|[^\s,;]+)"#,
            "${1}[redacted]",
        ),
        (
            r"(?i)\b((?:[\w-]*token|signature|credentials?|session[_ -]?id)\s*:\s*)[A-Za-z0-9+/_.=-]{16,}",
            "${1}[redacted]",
        ),
    ]
    .into_iter()
    .filter_map(|(rule, with)| pattern(rule).map(|re| (re, with)))
    .collect()
});

/// A run long enough to be a key with nothing saying so.
static LONG_RUN: Pattern = LazyLock::new(|| pattern(r"[A-Za-z0-9_-]{40,}"));

/// `text` with every secret in it hidden: headers, cookies, tokens, keys and `name=value`s.
pub fn secrets(text: &str) -> String {
    secrets_in(Cow::Borrowed(text)).into_owned()
}

fn secrets_in(text: Cow<'_, str>) -> Cow<'_, str> {
    let mut out = text;
    if SECRET_HINT.as_ref().is_some_and(|hint| hint.is_match(&out)) {
        for (rule, with) in SECRETS.iter() {
            if rule.is_match(&out) {
                out = Cow::Owned(rule.replace_all(&out, *with).into_owned());
            }
        }
    }
    let Some(long) = LONG_RUN.as_ref().filter(|long| long.is_match(&out)) else {
        return out;
    };
    let mut kept = String::with_capacity(out.len());
    let mut from = 0;
    for run in long.find_iter(&out) {
        if !random(out.get(..run.start()).unwrap_or(""), run.as_str()) {
            continue;
        }
        kept.push_str(out.get(from..run.start()).unwrap_or(""));
        kept.push_str(HIDDEN);
        from = run.end();
    }
    if from == 0 {
        return out;
    }
    kept.push_str(out.get(from..).unwrap_or(""));
    Cow::Owned(kept)
}

/// Whether a long run is a key, not a name or an id: capitals, small letters and digits mixed all through. An id that
/// says what it's of (`drive:…`, a key under a folder) stays, and so does a backtrace's symbol.
fn random(before: &str, run: &str) -> bool {
    if before.ends_with([':', '/', '.']) || run.starts_with('_') {
        return false;
    }
    let count = |test: fn(&u8) -> bool| run.as_bytes().iter().filter(|byte| test(byte)).count();
    count(u8::is_ascii_uppercase) >= 6
        && count(u8::is_ascii_lowercase) >= 6
        && count(u8::is_ascii_digit) >= 4
        && count(|byte| matches!(byte, b'-' | b'_')) <= 4
}

// ── Paths ──

/// Where a path from a disk's root starts: a top folder of macOS or Linux (WSL's `/mnt/c` with them), `~`, a Windows
/// drive, or a share (`\\wsl$\Ubuntu\…`). Edit's own routes (`/api/…`, `/p/…`) aren't paths.
static PATH: Pattern = LazyLock::new(|| {
    pattern(
        r"(?:\\?/)(?:Users|home|Volumes|private|var|tmp|mnt|media|root|opt|usr|etc|Applications|Library|System|Network|run|srv|nix|snap|bin|sbin|cores)(?:\\?/)+|(?:~|\$HOME|\$\{HOME\}|%USERPROFILE%)[/\\]|[A-Za-z]:(?:\\+|/)|\\{2,4}(?:\?\\{1,2})?[A-Za-z0-9._$-]{3,}\\+",
    )
});

/// Edit's home under anyone's home.
static EDIT_HOME: Pattern = LazyLock::new(|| {
    pattern(
        r"^(?:/Users/[^/\s]+|/home/[^/\s]+|/root|~)/(\.edit(?:-[a-z0-9-]+)?)(?:/|[^\w./-]|\.?$|\.\s)",
    )
});
/// Where exports go unless another folder was chosen (export_folder.rs).
static EDIT_EXPORTS: Pattern =
    LazyLock::new(|| pattern(r"^(?:/Users/[^/\s]+|/home/[^/\s]+|~)/((?:Movies|Videos)/Edit)/"));
/// The app itself, installed or in its disk image.
static EDIT_APP: Pattern = LazyLock::new(|| {
    pattern(
        r"^(?:(/Applications)|~/Applications|/Users/[^/\s]+/Applications|/Volumes/[^/]+|/private/var/folders/[^\s]*?|/private/tmp/[^/\s]+)/(Edit\.app)(?:/|[^\w./-]|\.?$|\.\s)",
    )
});
/// A crate's source, as a backtrace names it: its folder's name onwards.
static CRATE: Pattern = LazyLock::new(|| pattern(r"^[^\s:]*/registry/src/[^/\s:]+/"));

/// An export's file, all that's said of a chosen folder: that folder may be the Desktop.
static EXPORTED: Pattern =
    LazyLock::new(|| pattern(r"^/[^/\\:\x22\n]+?\.(?:mp4|mov|webm|gif|mp3|wav|srt|zip)\b"));

/// The endings `[path]` keeps: what a file is. Any other could be part of a name (`/Users/jo.smith`).
const ENDINGS: &[&str] = &[
    "3gp",
    "7z",
    "aac",
    "aep",
    "ai",
    "aif",
    "aiff",
    "app",
    "ass",
    "avi",
    "bmp",
    "braw",
    "caf",
    "crash",
    "crdownload",
    "css",
    "csv",
    "cube",
    "db",
    "dll",
    "dmg",
    "doc",
    "docx",
    "download",
    "drp",
    "dylib",
    "exe",
    "fcpxml",
    "flac",
    "flv",
    "gif",
    "gz",
    "heic",
    "heif",
    "html",
    "icns",
    "ips",
    "jpeg",
    "jpg",
    "js",
    "json",
    "jsonl",
    "log",
    "lut",
    "m2ts",
    "m4a",
    "m4v",
    "md",
    "mjs",
    "mkv",
    "mov",
    "mp3",
    "mp4",
    "mpeg",
    "mpg",
    "mts",
    "mxf",
    "ogg",
    "opus",
    "otf",
    "pages",
    "part",
    "partial",
    "pdf",
    "pkg",
    "plist",
    "png",
    "prproj",
    "psd",
    "py",
    "r3d",
    "rar",
    "rs",
    "rtf",
    "sh",
    "so",
    "sock",
    "sqlite",
    "srt",
    "svg",
    "swift",
    "tar",
    "tgz",
    "tif",
    "tiff",
    "tmp",
    "toml",
    "ts",
    "tsv",
    "ttf",
    "txt",
    "vtt",
    "wasm",
    "wav",
    "webm",
    "webp",
    "wmv",
    "woff",
    "woff2",
    "xls",
    "xlsx",
    "xml",
    "yaml",
    "yml",
    "ytdl",
    "zip",
];

fn paths(line: &str, places: &Places) -> String {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while let Some(start) = next_path(line, at, places) {
        out.push_str(line.get(at..start).unwrap_or(""));
        let rest = line.get(start..).unwrap_or("");
        let quote = line
            .get(..start)
            .and_then(|before| before.chars().next_back());
        if let Some((shown, taken)) = own(rest, places) {
            // Edit's own: only where it starts is rewritten; the rest of the word is kept as it is.
            let word = rest
                .get(taken..)
                .unwrap_or("")
                .find(|char: char| char.is_whitespace() || "\"'`<>|".contains(char))
                .map_or(rest.len(), |end| taken + end);
            out.push_str(&shown);
            out.push_str(rest.get(taken..word).unwrap_or(""));
            at = start + word;
            continue;
        }
        let whole = path_end(rest, quote);
        let path = rest.get(..whole).unwrap_or(rest);
        out.push_str("[path]");
        if let Some(ending) = ending(path) {
            out.push('.');
            out.push_str(ending);
        }
        // Never stuck where it is: a match is at least a character long.
        at = start + whole.max(1);
        while !line.is_char_boundary(at) {
            at += 1;
        }
    }
    out.push_str(line.get(at..).unwrap_or(""));
    out
}

/// Where the next path starts from `at`: not in the middle of another word (`assets/tmp/x`, `/v1/media/x`), except
/// for a person's or a volume's folder, which is one wherever it's written (`-i/Users/…`).
fn next_path(line: &str, at: usize, places: &Places) -> Option<usize> {
    let pattern = PATH.as_ref()?;
    let mut from = at;
    let known = [&places.home, &places.exports]
        .into_iter()
        .flatten()
        .filter_map(|own| line.get(at..)?.find(own.as_str()).map(|found| at + found))
        .min();
    let found = loop {
        let Some(found) = pattern.find_at(line, from) else {
            break None;
        };
        let before = line
            .get(..found.start())
            .and_then(|before| before.chars().next_back());
        let inside = before.is_some_and(|char| {
            char.is_alphanumeric() || matches!(char, '.' | '_' | '-' | ']' | '~')
        });
        let someones = ["/Users", "/Volumes"]
            .iter()
            .any(|folder| found.as_str().starts_with(folder));
        if !inside || (someones && before != Some('~')) {
            break Some(found.start());
        }
        from = found.end().max(found.start() + 1);
    };
    match (known, found) {
        (Some(known), Some(found)) => Some(known.min(found)),
        (known, found) => known.or(found),
    }
}

/// How one of Edit's own places is written at the start of `rest`, and how much of `rest` that is. `None`: not Edit's.
fn own(rest: &str, places: &Places) -> Option<(String, usize)> {
    let word = rest
        .find(char::is_whitespace)
        .and_then(|end| rest.get(..end))
        .unwrap_or(rest);
    // Out of Edit's folder again.
    if word.contains("/../") || word.ends_with("/..") {
        return None;
    }
    let group = |pattern: &Pattern, n: usize| {
        let found = pattern.as_ref()?.captures(rest)?.get(n)?;
        Some((found.as_str().to_owned(), found.end()))
    };
    if let Some((name, end)) = group(&EDIT_HOME, 1).or_else(|| group(&EDIT_EXPORTS, 1)) {
        return Some((format!("~/{name}"), end));
    }
    if let Some((name, end)) = group(&EDIT_APP, 2) {
        let there = group(&EDIT_APP, 1).map_or(String::new(), |(folder, _)| format!("{folder}/"));
        return Some((format!("{there}{name}"), end));
    }
    let under = |folder: &Option<String>| {
        let folder = folder.as_deref()?;
        let after = rest.strip_prefix(folder)?;
        let ends = after
            .chars()
            .next()
            .is_none_or(|char| !(char.is_alphanumeric() || "._- ".contains(char)));
        ends.then_some((folder.len(), after))
    };
    if let Some((length, _)) = under(&places.home) {
        return Some(("[edit home]".to_owned(), length));
    }
    if let Some((length, after)) = under(&places.exports) {
        if EXPORTED.as_ref().is_some_and(|file| file.is_match(after)) {
            return Some(("[exports]".to_owned(), length));
        }
    }
    let source = CRATE.as_ref()?.find(rest)?;
    Some((String::new(), source.end()))
}

/// How long the path at the start of `rest` is, `quote` being the character before it. Names have spaces, and a log
/// line doesn't say where one ends: in quotes, at the closing one; else at the end of the first word that ends as a
/// file does, or of the last word still in a folder and the file name after it.
fn path_end(rest: &str, quote: Option<char>) -> usize {
    let closing = match quote {
        Some('"') => Some('"'),
        Some('\'') => Some('\''),
        Some('`') => Some('`'),
        Some('“') => Some('”'),
        Some('‘') => Some('’'),
        _ => None,
    };
    if let Some(closing) = closing {
        // `'…/JJ's film.mp4'`: an apostrophe inside a name isn't the end.
        let end = rest.char_indices().find(|(at, char)| {
            *char == closing
                && rest
                    .get(at + char.len_utf8()..)
                    .and_then(|after| after.chars().next())
                    .is_none_or(|next| closing == '"' || !next.is_alphanumeric())
        });
        if let Some((end, _)) = end {
            return rest.get(..end).unwrap_or(rest).trim_end_matches('\\').len();
        }
    }
    let part = hard_end(rest);
    let words = words(part);
    let Some(first) = words.first().copied() else {
        return part.len();
    };
    let done = |end: usize| tidy(part.get(..end).unwrap_or(part));
    if words.len() == 1 || ending(part.get(..first.1).unwrap_or("")).is_some() {
        return done(first.1);
    }
    let text = |(from, to): (usize, usize)| part.get(from..to).unwrap_or("");
    // Still in a folder: the last word with a separator in it.
    let near = words.get(1..words.len().min(40)).unwrap_or_default();
    let folder = near.iter().rposition(|word| {
        text(*word)
            .trim_end_matches(['/', '\\'])
            .contains(['/', '\\'])
    });
    let (last, after) = match folder {
        Some(at) => (
            near.get(at).copied().unwrap_or(first),
            near.get(at + 1..).unwrap_or_default(),
        ),
        None => (first, near),
    };
    if folder.is_some() && ending(text(last)).is_some() {
        return done(last.1);
    }
    // The file's own name with spaces in it.
    if let Some(file) = after
        .iter()
        .take(16)
        .find(|word| ending(text(**word)).is_some())
    {
        return done(file.1);
    }
    // A folder's: the words that go on as a name does.
    let mut end = last.1;
    for word in after {
        let named = text(*word)
            .chars()
            .next()
            .is_some_and(|char| char.is_uppercase() || char.is_numeric() || "&-+#(".contains(char));
        if !named {
            break;
        }
        end = word.1;
    }
    done(end)
}

/// The end of what could still be the path: a quote, a `:` (past a Windows drive's), another path or a flag after it.
fn hard_end(rest: &str) -> &str {
    let mut end = rest.len();
    let mut space = false;
    let mut chars = rest.char_indices().peekable();
    while let Some((at, char)) = chars.next() {
        let after = rest.get(at + char.len_utf8()..).unwrap_or("");
        if matches!(
            char,
            '"' | '<' | '>' | '|' | ';' | '`' | '\r' | '→' | '·' | '“' | '”'
        ) || (char == ':' && at != 1)
        {
            end = at;
            break;
        }
        if space
            && (after_starts(char, after, "/")
                || after_starts(char, after, "~/")
                || after_starts(char, after, "\\\\")
                || (char.is_ascii_alphabetic()
                    && (after.starts_with(":\\") || after.starts_with(":/")))
                || (char == '-' && after.starts_with(|next: char| next.is_ascii_alphabetic())))
        {
            end = at;
            break;
        }
        space = char.is_whitespace();
    }
    rest.get(..end)
        .unwrap_or(rest)
        .trim_end()
        .trim_end_matches('\\')
}

fn after_starts(char: char, after: &str, with: &str) -> bool {
    let mut with = with.chars();
    with.next() == Some(char) && after.starts_with(with.as_str())
}

/// Each word of `text`, by where it starts and ends.
fn words(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = None;
    for (at, char) in text.char_indices() {
        match (char.is_whitespace(), from) {
            (true, Some(start)) => {
                out.push((start, at));
                from = None;
            }
            (false, None) => from = Some(at),
            _ => {}
        }
    }
    if let Some(start) = from {
        out.push((start, text.len()));
    }
    out
}

/// A path's length without the sentence's punctuation after it.
fn tidy(path: &str) -> usize {
    path.trim_end_matches(['.', ',', ')', ']', '}', '\'', '’', '\\', '!', '?'])
        .len()
}

/// The ending of the file `path` names, when it's a known one.
fn ending(path: &str) -> Option<&str> {
    let path = path.get(..tidy(path))?;
    let name = path.rsplit(['/', '\\']).next()?;
    let (stem, ending) = name.rsplit_once('.')?;
    (!stem.is_empty()
        && ENDINGS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(ending)))
    .then_some(ending)
}

// ── JSON ──

/// A line that is a JSON object or list, cleaned inside its strings alone; every other byte stays. `None`: not JSON.
fn json_line(line: &str, places: &Places) -> Option<String> {
    if !line.trim_start().starts_with(['{', '['])
        || serde_json::from_str::<serde::de::IgnoredAny>(line).is_err()
    {
        return None;
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut from = 0;
    // The name the next value is given.
    let mut name: Option<String> = None;
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        if *byte != b'"' {
            if matches!(byte, b',' | b'{' | b'[' | b'}' | b']') {
                name = None;
            }
            at += 1;
            continue;
        }
        let mut end = at + 1;
        while let Some(byte) = bytes.get(end) {
            match byte {
                b'\\' => end += 2,
                b'"' => break,
                _ => end += 1,
            }
        }
        let end = end + 1;
        let raw = line.get(at..end)?;
        let text: String = serde_json::from_str(raw).ok()?;
        let is_name = bytes
            .get(end..)?
            .iter()
            .find(|byte| !byte.is_ascii_whitespace())
            == Some(&b':');
        let clean = if !is_name && name.as_deref().is_some_and(secret_name) {
            HIDDEN.to_owned()
        } else {
            text.split('\n')
                .map(|line| plain(line, places))
                .collect::<Vec<_>>()
                .join("\n")
        };
        if clean != text {
            out.push_str(line.get(from..at)?);
            out.push_str(&serde_json::to_string(&clean).ok()?);
            from = end;
        }
        name = is_name.then_some(text);
        at = end;
    }
    out.push_str(line.get(from..)?);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places() -> Places {
        Places::new(
            Some(Path::new("/Users/jo/.edit")),
            Some("/Volumes/Jo Work/Exports"),
        )
    }

    fn said(text: &str) -> String {
        for_team_at(text, &places())
    }

    #[test]
    fn a_path_leaves_as_its_ending_on_every_system() {
        for (given, wanted) in [
            // macOS
            (
                "reading /Users/jo.smith/Movies/clip.mp4: No such file",
                "reading [path].mp4: No such file",
            ),
            (
                "reading /Users/jo/My Films/A - B, take 2.mov: denied",
                "reading [path].mov: denied",
            ),
            ("/Volumes/Jo Private is full", "[path] is full"),
            (
                "the folder /Volumes/Jo Private/Old Cases isn't there",
                "the folder [path] isn't there",
            ),
            (
                "opened '/Users/jo/Jo's film.mp4' again",
                "opened '[path].mp4' again",
            ),
            (
                "opened \"/Users/jo/taxes 2025\" again",
                "opened \"[path]\" again",
            ),
            (
                "/private/var/folders/ab/T/x.png, then /Users/jo/b.wav.",
                "[path].png, then [path].wav.",
            ),
            (
                "copying /Users/jo/a b.mp4 to /Volumes/Jo/c d.mp4",
                "copying [path].mp4 to [path].mp4",
            ),
            (
                "ffmpeg -i /Users/jo/in here -c copy ~/Desktop/out.mp4",
                "ffmpeg -i [path] here -c copy [path].mp4",
            ),
            ("cd ~/Documents/Divorce", "cd [path]"),
            // Linux
            ("/home/jo/video/clip.MKV:12:5", "[path].MKV:12:5"),
            ("/run/media/jo/DISK/a.mxf (1.2 GB)", "[path].mxf (1.2 GB)"),
            // Windows and WSL
            (
                r"C:\Users\Jo Smith\Videos\clip.mp4: denied",
                "[path].mp4: denied",
            ),
            (r"at C:/Users/jo/x.txt", "at [path].txt"),
            (r"\\wsl$\Ubuntu\home\jo\clip.mp4", "[path].mp4"),
            (r"\\nas\jo\clip.mp4", "[path].mp4"),
            ("/mnt/c/Users/jo/Videos/clip.mp4", "[path].mp4"),
            // JSON written in a line of words.
            (
                r#"asked {"file":"\/Users\/jo\/a.mp4"} of it"#,
                r#"asked {"file":"[path].mp4"} of it"#,
            ),
        ] {
            assert_eq!(said(given), wanted, "{given}");
        }
    }

    #[test]
    fn no_name_of_a_person_a_folder_or_a_volume_is_left() {
        for given in [
            "import /Users/josmith/Secret Case/Interview With Ann/part one.mp4 failed: Permission denied",
            "import /Volumes/josmith disk/Secret/part one.mp4 failed",
            "import /home/josmith/Secret Case/x.mov failed",
            r"import C:\Users\josmith\Secret Case\Ann\x.mov failed",
            r"import \\wsl.localhost\Ubuntu\home\josmith\Secret\x.mov failed",
            r#"{"error":"import C:\\Users\\josmith\\Secret\\x.mov failed"}"#,
            "-i/Users/josmith/Secret/x.mov",
            "$HOME/Secret/josmith.mov",
            "file:///Users/josmith/Secret/x.mov",
            "~/.edit/../Secret/josmith.mov",
        ] {
            let out = said(given);
            for name in ["josmith", "Secret", "Case", "Ann", "one"] {
                assert!(!out.contains(name), "{given}: {out}");
            }
        }
    }

    #[test]
    fn edits_own_paths_and_routes_stay() {
        for (given, wanted) in [
            ("/Users/jo/.edit/cache/cloud/ab/x.mp4", "~/.edit/cache/cloud/ab/x.mp4"),
            ("/home/jo/.edit-dev/logs/edit.log: full", "~/.edit-dev/logs/edit.log: full"),
            ("~/.edit/projects/p1/project.json", "~/.edit/projects/p1/project.json"),
            ("/Users/jo/Movies/Edit/The film.mp4", "~/Movies/Edit/The film.mp4"),
            ("/Volumes/Jo Work/Exports/The film.mp4 is 2 GB", "[exports]/The film.mp4 is 2 GB"),
            ("/Volumes/Jo Work/Exports/Taxes/2025.pdf", "[path].pdf"),
            ("/Applications/Edit.app/Contents/MacOS/edit-window", "/Applications/Edit.app/Contents/MacOS/edit-window"),
            ("/Volumes/Edit 1/Edit.app/Contents", "Edit.app/Contents"),
            (
                "at /Users/runner/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.2/src/runtime.rs:45:9",
                "at tokio-1.2/src/runtime.rs:45:9",
            ),
            ("GET /api/projects/p1766000000000-1/media/x.mp4 answered 404", "GET /api/projects/p1766000000000-1/media/x.mp4 answered 404"),
            ("/v1/media/x and/or 720p/1080p, crates/edit-server/src/x.rs:1:2", "/v1/media/x and/or 720p/1080p, crates/edit-server/src/x.rs:1:2"),
            ("job drive:1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCd: waiting", "job drive:1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCd: waiting"),
            ("script 0b3c2a10-1111-4222-8333-444455556666 export-abc234", "script 0b3c2a10-1111-4222-8333-444455556666 export-abc234"),
        ] {
            assert_eq!(said(given), wanted, "{given}");
        }
        // Another home than usual names no volume.
        let other = Places::new(Some(Path::new("/Volumes/Jo/edit-home")), None);
        assert_eq!(
            for_team_at("/Volumes/Jo/edit-home/cache/x.mp4", &other),
            "[edit home]/cache/x.mp4"
        );
        // A second time changes nothing.
        let once = said("/Users/jo/a.mp4 token=abc /Users/jo/.edit/x https://a.b/c");
        assert_eq!(said(&once), once);
    }

    #[test]
    fn secrets_go_whatever_they_are_written_in() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl";
        for given in [
            format!("sent Authorization: Bearer {jwt}"),
            format!("it said {jwt} twice"),
            "Cookie: LOGIN_INFO=c2lnbmF0dXJl; SID=c2lnbmF0dXJl".to_owned(),
            "EDIT_API_TOKEN=c2lnbmF0dXJl next".to_owned(),
            "password: c2lnbmF0dXJl".to_owned(),
            "GET /x?token=c2lnbmF0dXJl&a=1".to_owned(),
            r#"{"access_token":"c2lnbmF0dXJl","n":1}"#.to_owned(),
            r#"answered {"access_token": "c2lnbmF0dXJl"}"#.to_owned(),
            r#"answered {\"client_secret\":\"c2lnbmF0dXJl\"}"#.to_owned(),
            "the key sk-ant-c2lnbmF0dXJl0123".to_owned(),
            "the key ghp_c2lnbmF0dXJl0123456789".to_owned(),
            "ran with Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uvc2lnbmF0dXJl".to_owned(),
            "token: c2lnbmF0dXJlc2lnbmF0dXJl".to_owned(),
            r"https:\/\/a.example\/c2lnbmF0dXJl".to_owned(),
            r#"{"url":"https:\/\/a.example\/c2lnbmF0dXJl"}"#.to_owned(),
            "wss://a.example/c2lnbmF0dXJl s3://bucket/c2lnbmF0dXJl".to_owned(),
        ] {
            let out = said(&given);
            assert!(!out.contains("c2lnbmF0dXJl"), "{given}: {out}");
        }
        // Words about them stay.
        for kept in [
            "the relay refused the token: it has expired",
            "tokens: 4096, max_tokens 300",
        ] {
            assert_eq!(said(kept), kept);
        }
    }

    #[test]
    fn a_json_line_stays_json_with_its_ids_and_numbers() {
        let line = r#"{"id":"export-abc234","job":"export-abc234","subject":"p1766000000000-1","start":1766000000000,"ms":12.50,"reason":"\"/Users/jo/a b.mp4\" said:\n\tno \u00e9","waits":{"/Users/jo/x":3},"token":"abc","tokens":12}"#;
        let out = said(line);
        let read: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(read["reason"], "\"[path].mp4\" said:\n\tno é");
        assert_eq!(read["waits"]["[path]"], 3);
        assert_eq!(read["token"], "[redacted]");
        assert_eq!(read["tokens"], 12);
        assert!(out.starts_with(r#"{"id":"export-abc234","job":"export-abc234","subject":"p1766000000000-1","start":1766000000000,"ms":12.50,"#));
        // One with nothing to take out is the same bytes; one cut short is read as words.
        let same = r#"{"id":"a-1", "ms":1.0,"name":"caf\u00e9"}"#;
        assert_eq!(said(same), same);
        assert_eq!(said(r#"{"at":"/Users/jo/a.mp4"#), r#"{"at":"[path].mp4"#);
    }

    #[test]
    fn a_log_line_keeps_its_shape_and_an_earlier_builds_says_no_more_than_todays() {
        assert_eq!(
            said("2026-12-23 10:00:00.123 WARN [media] /Users/jo/a.mp4: bad\n  more\n"),
            "2026-12-23 10:00:00.123 WARN [media] [path].mp4: bad\n  more\n"
        );
        assert_eq!(
            said("memory is nearly out (0.4 GB available): Edit holds 1.0 GB in its server; the biggest on the machine: Slack 3.0 GB, chrome 2.0 GB (/Users/jo/.edit/memory/tight-1.json)"),
            "memory is nearly out (0.4 GB available): Edit holds 1.0 GB in its server"
        );
        assert_eq!(
            said("update when idle asked (the window was used 3 min ago)"),
            "update when idle asked (Edit is in use)"
        );
        assert_eq!(said("in use (idle 3 of 15 minutes)"), "Edit is in use");
    }

    #[test]
    fn a_whole_chunk_takes_a_moment() {
        let lines = [
            "2026-12-23 10:00:00.123 INFO [cloud] upload of p1766000000000-1: 12 of 40 parts, 3.2 MB/s",
            "2026-12-23 10:00:00.123 WARN [media] /Users/jo/My Films/clip one.mp4: Invalid NAL unit size",
            r#"{"id":"abcz1","job":"export-abc234","kind":"export","name":"decode","start":1766000000000,"ms":12,"outcome":"ok","attrs":{"path":"/Users/jo/a.mp4"}}"#,
        ];
        let text = lines.join("\n").repeat(17_000);
        assert!(text.len() > 5 << 20);
        let began = std::time::Instant::now();
        let out = said(&text);
        let took = began.elapsed();
        assert!(!out.contains("/Users/"));
        // Seconds even unoptimised on a busy machine; what it guards against is minutes.
        assert!(took.as_secs() < 30, "{took:?}");
        eprintln!("{} MB in {took:?}", text.len() >> 20);
    }
}
