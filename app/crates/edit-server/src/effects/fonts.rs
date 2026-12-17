//! Fonts an effect can use beyond Edit's own faces (fonts.ts). Two places:
//!
//! - a project's own: fetch_font brings a Google Fonts family (every one there
//!   is open-licensed for video) into `<project media>/fonts/<slug>/`, for any
//!   of the project's effects to use by name at once;
//! - V2's cloud: a teacher keeps one there (save_to_library kind font), and
//!   every agent's effects have it by name from then on, a copy kept here
//!   (`<cache>/v2-fonts/<name>-v<n>/`).
//!
//! Each is a folder of its font files and `font.json` (its family and faces).
//! The effect page gets their @font-face lines ahead of its code, as it gets
//! Edit's own (effects.ts), and their files at `edit-fonts/<slug>/<file>`. What
//! a page's code names of them is part of its render's key (`key_of`), so a
//! font changed or added draws again only what uses it.
//!
//! What an effect's code asks for and hasn't (`named_in`, `missing_of`) is said
//! in its look and its render's answer, and fetched from Google Fonts when
//! Google has it (`fetch_named`), so it's drawn as asked, never in a stand-in.

pub mod project;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::store::Store;

/// One weight and style of a family, by its file in the family's folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Face {
    pub weight: u32,
    pub style: String,
    pub file: String,
}

/// A family kept in a folder of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Font {
    /// Its folder's name, and its address under edit-fonts/.
    pub slug: String,
    pub family: String,
    pub faces: Vec<Face>,
    /// Where it came from, and its licence.
    pub source: String,
    pub dir: PathBuf,
}

pub const MANIFEST: &str = "font.json";

/// A family's folder name: "Reenie Beanie" → "reenie-beanie".
pub fn slug_of(family: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for char in family.to_lowercase().chars() {
        if char.is_ascii_lowercase() || char.is_ascii_digit() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(char);
        } else {
            dash = true;
        }
    }
    out.chars()
        .take(60)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned()
}

/// A project's own fonts' folder.
pub fn project_dir(store: &Store, project: &str) -> PathBuf {
    store.uploads_dir(project).join("fonts")
}

/// The family kept in `dir` (named `slug`), when its manifest is whole and a face of it is there.
pub fn read(dir: &Path, slug: &str) -> Option<Font> {
    if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
        || !std::fs::symlink_metadata(dir.join(MANIFEST)).is_ok_and(|meta| meta.is_file())
    {
        return None;
    }
    let text = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
    let given: serde_json::Value = serde_json::from_str(&text).ok()?;
    let family = given.get("family")?.as_str()?.to_owned();
    if family.contains(['<', '>', '"', '\\', '\n', '\r']) {
        return None;
    }
    let faces: Vec<Face> = given
        .get("faces")?
        .as_array()?
        .iter()
        .filter_map(|face| {
            let file = face.get("file")?.as_str()?.to_owned();
            if !project::filename(&file)
                || !std::fs::symlink_metadata(dir.join(&file)).is_ok_and(|meta| meta.is_file())
            {
                return None;
            }
            Some(Face {
                weight: face
                    .get("weight")
                    .and_then(serde_json::Value::as_f64)
                    .map_or(400, |weight| weight as u32),
                style: face
                    .get("style")
                    .and_then(serde_json::Value::as_str)
                    .filter(|style| matches!(*style, "normal" | "italic" | "oblique"))
                    .unwrap_or("normal")
                    .to_owned(),
                file,
            })
        })
        .collect();
    if faces.is_empty() {
        return None;
    }
    let source = given
        .get("source")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    Some(Font {
        slug: slug.to_owned(),
        family,
        faces,
        source,
        dir: dir.to_path_buf(),
    })
}

/// The project's own fonts, by their folders' names as the disk lists them.
pub fn project_fonts(store: &Store, project: &str) -> Vec<Font> {
    let root = project_dir(store, project);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    // fs.readdirSync's order: by name.
    names.sort();
    names
        .iter()
        .filter(|name| !name.starts_with('.') && !name.ends_with(".partial"))
        .filter_map(|name| read(&root.join(name), name))
        .collect()
}

/// Every font an effect of a project has beyond Edit's own: its own first, then the library's (`cloud`; by family,
/// the project's wins).
pub fn fonts_for(store: &Store, project: &str, cloud: &[Font]) -> Vec<Font> {
    let own = project_fonts(store, project);
    let mut all = own.clone();
    all.extend(
        cloud
            .iter()
            .filter(|font| {
                !own.iter()
                    .any(|mine| mine.family == font.family || mine.slug == font.slug)
            })
            .cloned(),
    );
    all
}

/// Their @font-face lines, for the page (files at edit-fonts/<slug>/<file>).
pub fn faces_of(fonts: &[Font]) -> String {
    fonts
        .iter()
        .flat_map(|font| {
            font.faces.iter().map(move |face| {
                format!(
                    "@font-face {{ font-family: \"{}\"; font-weight: {}; font-style: {}; src: url(edit-fonts/{}/{}); }}",
                    font.family, face.weight, face.style, font.slug, face.file
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A font file an effect page asks for at edit-fonts/<slug>/<file>, or None.
pub fn file_of(fonts: &[Font], slug: &str, file: &str) -> Option<PathBuf> {
    let font = fonts.iter().find(|one| one.slug == slug)?;
    let face = font.faces.iter().find(|one| one.file == file)?;
    Some(font.dir.join(&face.file))
}

/// These fonts as a render's key has them: each family with its files and their sizes.
pub fn key_of(fonts: &[Font]) -> String {
    fonts
        .iter()
        .map(|font| {
            let files = font
                .faces
                .iter()
                .map(|face| {
                    let size =
                        std::fs::metadata(font.dir.join(&face.file)).map_or(0, |meta| meta.len());
                    format!("{}@{size}", face.file)
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{}:{files}", font.family)
        })
        .collect::<Vec<_>>()
        .join(";")
}

// ---------------------------------------------------------------- fonts an effect names that it hasn't

/// Families that are the browser's own choice, never fetched or said.
const GENERIC: &[&str] = &[
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
    "emoji",
    "math",
    "fangsong",
    "inherit",
    "initial",
    "unset",
    "revert",
    "revert-layer",
    "-apple-system",
    "blinkmacsystemfont",
    "none",
    "default",
];

fn generic(family: &str) -> bool {
    GENERIC.contains(&family.to_lowercase().as_str())
}

#[allow(clippy::expect_used)]
fn pattern(text: &str) -> Regex {
    // The patterns below are constants: one that doesn't compile is a bug caught by the first test.
    Regex::new(text).expect("a constant pattern")
}

static FAMILY: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z][A-Za-z0-9 \-]{1,59}$"));
static LIST_PARTS: LazyLock<Regex> = LazyLock::new(|| pattern(r#""[^"]*"|'[^']*'|[^,]+"#));
static SPACES: LazyLock<Regex> = LazyLock::new(|| pattern(r"\s+"));
static SHORTHAND: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)(?:^|\s)\d[\d.]*(?:px|pt|em|rem|%|vh|vw|vmin|vmax|ex|ch|q|cm|mm|in|pc)(?:\s*/\s*[\d.]+[a-z%]*)?\s+(.+)$",
    )
});
static TEMPLATE_HOLE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\$\{[^}]*\}"));
static FONT_FACE_BLOCK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)@font-face\s*\{[^}]*\}"));
static FONT_FAMILY_IN: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)font-family\s*:\s*([^;}]+)"));
static NEW_FONT_FACE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"new\s+FontFace\s*\(\s*(["'`])"#));
static CSS_FAMILY: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)(?:font-family|--[\w-]*(?:font|family|typeface))\s*(?::|=)\s*"));
static SCRIPT_FAMILY: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"fontFamily\s*(?::|=)\s*(["'`])"#));
static CSS_SHORTHAND: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?m)(?:^|[\s{;,])font\s*:\s*"));
static SCRIPT_SHORTHAND: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(?:\.font\s*=|\bfont\s*:|fonts\.(?:load|check)\s*\()\s*(["'`])"#));

/// A family list ("'Special Elite', serif") as its families, quotes off.
fn families_of(list: &str) -> Vec<String> {
    LIST_PARTS
        .find_iter(list)
        .filter_map(|part| {
            let trimmed = part.as_str().trim();
            let unquoted = trimmed.strip_prefix(['"', '\'']).unwrap_or(trimmed);
            let unquoted = unquoted.strip_suffix(['"', '\'']).unwrap_or(unquoted);
            let name = SPACES.replace_all(unquoted.trim(), " ").into_owned();
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

/// A `font` shorthand ("bold 120px 'Special Elite', serif") as its families: what follows its size.
fn shorthand_families(value: &str) -> Vec<String> {
    SHORTHAND
        .captures(value.trim())
        .and_then(|found| found.get(1))
        .map_or_else(Vec::new, |rest| families_of(rest.as_str()))
}

/// A string literal's text, `${…}` in it a plain number (a size, a weight: a family is never one).
fn literal(text: &str) -> String {
    TEMPLATE_HOLE.replace_all(text, "0").into_owned()
}

/// What follows `from` up to the next `quote` on the same line (JavaScript's `((?:(?!\1).)*)\1`), and where it ends.
fn quoted_from(text: &str, from: usize, quote: char) -> Option<(String, usize)> {
    let rest = text.get(from..)?;
    for (at, char) in rest.char_indices() {
        if char == quote {
            return Some((rest.get(..at)?.to_owned(), from + at + char.len_utf8()));
        }
        if char == '\n' || char == '\r' || char == '\u{2028}' || char == '\u{2029}' {
            return None;
        }
    }
    None
}

/// The longest run from `from` of characters none of `stop`.
fn run_from(text: &str, from: usize, stop: &[char]) -> (String, usize) {
    let rest = text.get(from..).unwrap_or("");
    let end = rest
        .find(|char: char| stop.contains(&char))
        .unwrap_or(rest.len());
    (rest.get(..end).unwrap_or("").to_owned(), from + end)
}

/// The families an effect's code (a page, script, style or drawing) asks for, each stack's first that isn't generic,
/// as written; and those it declares itself (@font-face, `new FontFace`), which are its own (fonts.ts `namedIn`).
pub fn named_in(code: &str) -> (Vec<String>, Vec<String>) {
    let mut declared: Vec<String> = Vec::new();
    // Its own faces first, and out of what's read for names: a @font-face's family is one it has.
    let rest = FONT_FACE_BLOCK
        .replace_all(code, |block: &regex::Captures<'_>| {
            let text = block.get(0).map_or("", |all| all.as_str());
            if let Some(family) = FONT_FAMILY_IN.captures(text).and_then(|found| found.get(1)) {
                declared.extend(families_of(family.as_str()).into_iter().take(1));
            }
            " ".to_owned()
        })
        .into_owned();
    // `new FontFace("Family"` with the same quote closing it (JavaScript's backreference).
    let mut cleaned = String::with_capacity(rest.len());
    let mut kept_to = 0;
    let mut at = 0;
    while let Some(found) = NEW_FONT_FACE.captures_at(&rest, at) {
        let (Some(whole), Some(quote)) = (found.get(0), found.get(1)) else {
            break;
        };
        let quote_char = quote.as_str().chars().next().unwrap_or('"');
        let inner = rest.get(whole.end()..).unwrap_or("");
        let stop = inner.find(['"', '\'', '`']).unwrap_or(inner.len());
        let closes = inner.get(stop..).and_then(|tail| tail.chars().next()) == Some(quote_char);
        if closes {
            declared.push(inner.get(..stop).unwrap_or("").trim().to_owned());
            cleaned.push_str(rest.get(kept_to..whole.start()).unwrap_or(""));
            cleaned.push(' ');
            kept_to = whole.end() + stop + quote_char.len_utf8();
            at = kept_to;
        } else {
            at = whole.start() + 1;
        }
        if at >= rest.len() {
            break;
        }
    }
    cleaned.push_str(rest.get(kept_to..).unwrap_or(""));
    let rest = cleaned;
    let mut stacks: Vec<Vec<String>> = Vec::new();
    // CSS and SVG: font-family: a, b; font-family="a, b"; a custom property named for one (--title-font: "a").
    let mut from = 0;
    while let Some(found) = CSS_FAMILY.find_at(&rest, from) {
        let start = found.end();
        let next = rest.get(start..).and_then(|tail| tail.chars().next());
        let quoted = next
            .filter(|char| *char == '"' || *char == '\'')
            .and_then(|quote| {
                let (inner, end) = quoted_from(&rest, start + 1, quote)?;
                // Quoted, then a space, a slash or the tag's end (JavaScript's lookahead).
                let after = rest.get(end..).and_then(|tail| tail.chars().next());
                after
                    .is_some_and(|char| char.is_whitespace() || char == '/' || char == '>')
                    .then_some((inner, end))
            });
        let (value, end) =
            quoted.unwrap_or_else(|| run_from(&rest, start, &[';', '}', '\n', '<', '>']));
        if value.is_empty() && end == start {
            from = found.end().max(found.start() + 1);
        } else {
            stacks.push(families_of(&value));
            from = end.max(found.start() + 1);
        }
        if from >= rest.len() {
            break;
        }
    }
    // Script: fontFamily = "a, b" / fontFamily: '"a", b'.
    from = 0;
    while let Some(found) = SCRIPT_FAMILY.captures_at(&rest, from) {
        let (Some(whole), Some(quote)) = (found.get(0), found.get(1)) else {
            break;
        };
        let quote_char = quote.as_str().chars().next().unwrap_or('"');
        match quoted_from(&rest, whole.end(), quote_char) {
            Some((inner, end)) => {
                stacks.push(families_of(&literal(&inner)));
                from = end;
            }
            None => from = whole.start() + 1,
        }
        if from >= rest.len() {
            break;
        }
    }
    // The font shorthand: CSS font: …; and in script ctx.font = "…"; { font: "…" }; document.fonts.load("…").
    from = 0;
    while let Some(found) = CSS_SHORTHAND.find_at(&rest, from) {
        let start = found.end();
        let next = rest.get(start..).and_then(|tail| tail.chars().next());
        let begin = match next {
            Some('"' | '\'' | '`') => {
                // The lookahead refuses a quote: the regex gives back one space of `\s*` and starts there.
                let before = rest.get(..start).and_then(|head| head.chars().next_back());
                match before {
                    Some(space) if space.is_whitespace() => Some(start - space.len_utf8()),
                    _ => None,
                }
            }
            _ => Some(start),
        };
        match begin {
            Some(begin) => {
                let (value, end) = run_from(&rest, begin, &[';', '}', '\n', '<', '>']);
                if !value.is_empty() {
                    stacks.push(shorthand_families(&value));
                }
                from = end.max(found.start() + 1);
            }
            None => from = found.start() + 1,
        }
        if from >= rest.len() {
            break;
        }
    }
    from = 0;
    while let Some(found) = SCRIPT_SHORTHAND.captures_at(&rest, from) {
        let (Some(whole), Some(quote)) = (found.get(0), found.get(1)) else {
            break;
        };
        let quote_char = quote.as_str().chars().next().unwrap_or('"');
        match quoted_from(&rest, whole.end(), quote_char) {
            Some((inner, end)) => {
                stacks.push(shorthand_families(&literal(&inner)));
                from = end;
            }
            None => from = whole.start() + 1,
        }
        if from >= rest.len() {
            break;
        }
    }
    let mut named: Vec<String> = Vec::new();
    for stack in stacks {
        let Some(first) = stack.iter().find(|family| !generic(family)) else {
            continue;
        };
        // A stack that starts generic asks for the browser's own: never one to fetch.
        if stack.first().is_some_and(|one| generic(one))
            || !FAMILY.is_match(first)
            || first.starts_with(|char: char| char.is_ascii_digit())
        {
            continue;
        }
        if !named.iter().any(|one| one.eq_ignore_ascii_case(first)) {
            named.push(first.clone());
        }
    }
    (named, declared)
}

/// Of the families an effect asks for, those it hasn't: not Edit's own (`built_in`), the project's or the library's
/// (`have`), nor declared in its own code.
pub fn missing_of(
    named: &[String],
    declared: &[String],
    built_in: &[&str],
    have: &[Font],
) -> Vec<String> {
    let known: HashSet<String> = built_in
        .iter()
        .map(|family| family.to_lowercase())
        .chain(declared.iter().map(|family| family.to_lowercase()))
        .chain(have.iter().map(|font| font.family.to_lowercase()))
        .collect();
    named
        .iter()
        .filter(|family| !known.contains(&family.to_lowercase()))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------- fetching from Google Fonts

/// Google Fonts' stylesheet of a family at some weights (a plain request answers TTF files).
const CSS: &str = "https://fonts.googleapis.com/css2";
const NOT_ON_GOOGLE: Duration = Duration::from_secs(24 * 3600);
const FAILED_AGAIN: Duration = Duration::from_secs(5 * 60);

static FACE_BLOCK: LazyLock<Regex> = LazyLock::new(|| pattern(r"@font-face\s*\{([^}]*)\}"));
static FACE_URL: LazyLock<Regex> = LazyLock::new(|| pattern(r"src:\s*url\(([^)]+)\)"));
static FACE_WEIGHT: LazyLock<Regex> = LazyLock::new(|| pattern(r"font-weight:\s*(\d+)"));
static FACE_ITALIC: LazyLock<Regex> = LazyLock::new(|| pattern(r"font-style:\s*italic"));
static FONT_EXTENSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"\.(ttf|otf|woff2?)(?:\?|$)"));
static GOOGLE_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9 ]{2,60}$"));

/// What Google Fonts was asked lately: families it hasn't (asked again after a day) and fetches that failed (after a
/// few minutes), by name in lower case.
#[derive(Default)]
pub struct Asked {
    not_on_google: Mutex<HashMap<String, Instant>>,
    failed: Mutex<HashMap<String, Instant>>,
}

fn client() -> reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default()
    });
    CLIENT.clone()
}

/// `family` from Google Fonts into the project's fonts (every weight asked for that it has; the family's own when
/// none of them is), replacing what was there under its name. Answers it as kept.
pub async fn fetch_google(
    store: &Store,
    project: &str,
    family: &str,
    weights: &[u32],
) -> Result<Font, String> {
    let name = SPACES.replace_all(family.trim(), " ").into_owned();
    if !GOOGLE_NAME.is_match(&name) {
        return Err(format!("\"{family}\" isn't a Google Fonts family name (letters, digits and spaces: \"Reenie Beanie\", \"Caveat\")"));
    }
    let mut asked: Vec<u32> = weights
        .iter()
        .copied()
        .filter(|weight| (100..=900).contains(weight))
        .collect();
    asked.sort_unstable();
    asked.dedup();
    let encoded = name.replace(' ', "+");
    let query = |with_weights: bool| {
        if with_weights && !asked.is_empty() {
            format!(
                "{CSS}?family={encoded}:wght@{}",
                asked
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(";")
            )
        } else {
            format!("{CSS}?family={encoded}")
        }
    };
    let http = client();
    let fetch = |url: String| {
        let http = http.clone();
        async move {
            http.get(url)
                .send()
                .await
                .map_err(|error| error.to_string())
        }
    };
    let mut answer = fetch(query(true)).await?;
    // A weight the family hasn't: its own instead.
    if answer.status().as_u16() == 400 && !asked.is_empty() {
        answer = fetch(query(false)).await?;
    }
    if answer.status().as_u16() == 400 {
        return Err(format!("Google Fonts has no family \"{name}\": check its name on fonts.google.com (search_web), spelled as there"));
    }
    if !answer.status().is_success() {
        return Err(format!(
            "Google Fonts answered {} for {name}",
            answer.status().as_u16()
        ));
    }
    let css = answer.text().await.map_err(|error| error.to_string())?;
    let mut found: Vec<(u32, String, String)> = Vec::new();
    for block in FACE_BLOCK.captures_iter(&css) {
        let body = block.get(1).map_or("", |body| body.as_str());
        let Some(url) = FACE_URL.captures(body).and_then(|found| found.get(1)) else {
            continue;
        };
        let weight = FACE_WEIGHT
            .captures(body)
            .and_then(|found| found.get(1))
            .and_then(|weight| weight.as_str().parse().ok())
            .unwrap_or(400);
        let style = if FACE_ITALIC.is_match(body) {
            "italic"
        } else {
            "normal"
        };
        let url = url.as_str().to_owned();
        if url.starts_with("https://fonts.gstatic.com/")
            && !found.iter().any(|one| one.0 == weight && one.1 == style)
        {
            found.push((weight, style.to_owned(), url));
        }
    }
    if found.is_empty() {
        return Err(format!("Google Fonts gave no font files for {name}"));
    }
    let slug = slug_of(&name);
    let dir = project_dir(store, project).join(&slug);
    let partial = PathBuf::from(format!("{}.partial", dir.display()));
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial).map_err(|error| error.to_string())?;
    let mut faces = Vec::new();
    for (weight, style, url) in found {
        let got = fetch(url.clone()).await?;
        if !got.status().is_success() {
            return Err(format!(
                "Google Fonts' file for {name} {weight} answered {}",
                got.status().as_u16()
            ));
        }
        let extension = FONT_EXTENSION
            .captures(&url)
            .and_then(|found| found.get(1))
            .map_or("ttf", |found| found.as_str())
            .to_owned();
        let file = format!(
            "{}-{weight}{}.{extension}",
            name.replace(' ', ""),
            if style == "italic" { "i" } else { "" }
        );
        let bytes = got.bytes().await.map_err(|error| error.to_string())?;
        std::fs::write(partial.join(&file), &bytes).map_err(|error| error.to_string())?;
        faces.push(Face {
            weight,
            style,
            file,
        });
    }
    let source = "Google Fonts (open licence: free to use in videos)".to_owned();
    let manifest = json!({ "family": name, "faces": faces, "source": source });
    let text = serde_json::to_string_pretty(&manifest).map_err(|error| error.to_string())?;
    std::fs::write(partial.join(MANIFEST), text).map_err(|error| error.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&partial, &dir).map_err(|error| error.to_string())?;
    Ok(Font {
        slug,
        family: name,
        faces,
        source,
        dir,
    })
}

/// "special elite" as Google Fonts spells most families: "Special Elite".
fn titled(family: &str) -> String {
    let mut out = String::with_capacity(family.len());
    let mut start = true;
    for char in family.chars() {
        if start && char.is_ascii_lowercase() {
            out.push(char.to_ascii_uppercase());
        } else {
            out.push(char);
        }
        start = char.is_whitespace() || char == '-';
    }
    out
}

impl Asked {
    /// Family `family`, named in an effect's code, from Google Fonts into the project's fonts (as written, then as
    /// Google spells most): the font when it came, None when Google hasn't it or it couldn't be fetched now (each
    /// remembered a while, so a render isn't held up asking again).
    pub async fn fetch_named(&self, store: &Store, project: &str, family: &str) -> Option<Font> {
        let lower = family.to_lowercase();
        if self
            .not_on_google
            .lock()
            .get(&lower)
            .is_some_and(|at| at.elapsed() < NOT_ON_GOOGLE)
        {
            return None;
        }
        if self
            .failed
            .lock()
            .get(&lower)
            .is_some_and(|at| at.elapsed() < FAILED_AGAIN)
        {
            return None;
        }
        let mut tries = vec![family.to_owned()];
        let spelled = titled(family);
        if spelled != family {
            tries.push(spelled);
        }
        for name in tries {
            match fetch_google(store, project, &name, &[]).await {
                Ok(font) => {
                    self.failed.lock().remove(&lower);
                    return Some(font);
                }
                Err(said)
                    if said.contains("has no family")
                        || said.contains("isn't a Google Fonts family name") => {}
                Err(said) => {
                    self.failed.lock().insert(lower.clone(), Instant::now());
                    crate::diag::warn(
                        "effects",
                        &format!(
                            "{project}: the {family} font an effect names wasn't fetched: {said}"
                        ),
                    );
                    return None;
                }
            }
        }
        self.not_on_google.lock().insert(lower, Instant::now());
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_lower_case_and_hyphens() {
        assert_eq!(slug_of("Reenie Beanie"), "reenie-beanie");
        assert_eq!(slug_of("  Special  Elite! "), "special-elite");
        assert_eq!(titled("special elite"), "Special Elite");
    }

    #[test]
    fn names_are_read_from_code_as_fonts_ts_reads_them() {
        let (named, declared) = named_in(
            r#"<style>
              @font-face { font-family: "Mine"; src: url(a.ttf); }
              h1 { font-family: 'Special Elite', serif; }
              p { font: bold 120px "Caveat", cursive; }
              .x { font-family: serif, "Never"; }
            </style>
            <script>
              ctx.font = `600 ${size}px "Permanent Marker"`;
              el.style.fontFamily = "Oswald, sans-serif";
              new FontFace('Loaded', 'url(b.ttf)');
            </script>"#,
        );
        assert_eq!(declared, vec!["Mine".to_owned(), "Loaded".to_owned()]);
        assert_eq!(
            named,
            vec![
                "Special Elite".to_owned(),
                "Oswald".to_owned(),
                "Caveat".to_owned(),
                "Permanent Marker".to_owned()
            ]
        );
        let missing = missing_of(&named, &declared, &["Geist", "Oswald"], &[]);
        assert_eq!(missing, vec!["Special Elite", "Caveat", "Permanent Marker"]);
    }
}
