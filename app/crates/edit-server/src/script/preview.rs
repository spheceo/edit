//! A script read as an Edit project's import reads it (script.ts `parse` and compilation_input.ts
//! `readCompilation`), for `POST /api/scripts/preview` and a project's script (`POST /api/projects/{id}/script`).
//!
//! What's read: a Google Doc's HTML export (Drive's, through the relay's Google gateway as the signed-in person, else
//! the Doc's public link), its words pasted in, or lines of sources (Docs, Drive files and folders, YouTube videos,
//! posts, a Trello card) as a compilation. A Doc's paragraphs become footage ranges ("01:31 - 01:37", each on the file
//! its link names, or the last one linked) and narration between them (cut-ins); its comments are each block's notes
//! ("first words....last words" picks a range's spoken words). Reused scripts a Doc links are read in where they're
//! linked, at any depth (`join_cases`), and a finished video named by its review link is looked up before anything
//! is saved. A source pasted twice, or beside a Trello card that already holds it, is read once
//! (`sources::same_source`) and said as `duplicatesDropped`. `summary` is what the import dialog shows: files, footage
//! ranges, cut-ins and seconds.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use base64::Engine;
use edit_core::ScriptBlock;
use regex::Regex;
use reqwest::Method;
use serde_json::{json, Map, Value};

use crate::App;

/// A narration's cut-in card lasts this long until there's a voice-over.
pub const CUT_IN_SECONDS: f64 = 3.0;
/// The label of a footage block that plays a reused video whole.
pub const REUSE: &str = "Reuse (the whole video)";
/// The label of a compilation's source played whole until it's cut.
pub const WHOLE_SOURCE: &str = "Source (the whole video)";
/// The note on each block of a reused script: kept as written.
pub const REUSED_SCRIPT_NOTE: &str = "Reused script (preserve ranges and cut-in words): ";
/// The note on a script's first narration that carries its recording's link.
pub const RECORDING_NOTE: &str = "Voice-over recording: ";
/// The note a chapter title leaves on the narration after it.
pub const CHAPTER_NOTE: &str = "Chapter title (on screen, not voiced): ";
/// A finished video's script file before it's looked up.
const FINISHED_LINK: &str = "feedback:";
/// A post's script file: `post:<its canonical link, base64url>`.
const POST: &str = "post:";
/// How deep reused scripts may nest.
const REUSE_DEPTH: usize = 6;
const MOST_SOURCES: usize = 40;
const DOC_MOST_BYTES: usize = 20_000_000;
const GOOGLE_API: &str = "https://www.googleapis.com/";
const THIS_MACHINE: &str = if cfg!(target_os = "macos") {
    "this Mac"
} else {
    "this computer"
};

type Pattern = LazyLock<Option<Regex>>;

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: Pattern = LazyLock::new(|| Regex::new($re).ok());
    };
}

pattern!(
    RECORDING_LINE,
    r"(?i)^(voice[\s-]?over|vo|recording|narration)( recording)?\s*[:\-–—]"
);
pattern!(
    META_LINE,
    r"(?i)^(total\s+)?(time|duration|length|run\s?time|word count)\s*[:=\-–—]"
);
pattern!(SENTENCE_END, r#"[.!?…]["'”’)\]]*$"#);
pattern!(REUSE_WORD, r"(?i)^\(?\s*re-?use\s*\)?$");
pattern!(CASE_COMMENT, r"(?i)^case\s*(?:#|no\.?|number)?\s*(\d+)\b");
pattern!(REUSE_NOTE, r"(?i)^reuse:\s*(\S+)");
pattern!(DOC_LINK, r"https://docs\.google\.com/document/d/[\w-]+\S*");
pattern!(DOC_URL, r"\bhttps?://docs\.google\.com/\S+");
pattern!(ANY_URL, r"https?://\S+");
pattern!(WORD, r"\p{L}[\p{L}'’]*");
pattern!(LEADING_JOINS, r"^[\s()\[\]+&,]+");
pattern!(TRAILING_JOINS, r"[\s(\[+&,]+$");
pattern!(LABEL_END, r"[:\-–—]$");
pattern!(HEADER_WORD, r"^\s*([A-Za-z]+)");
pattern!(
    QUOTED,
    r#"^\s*["“”][^"“”]+["“”](?:\s*["“”][^"“”]+["“”])*\s*$"#
);
pattern!(
    BOLD_CLASS,
    r"\.([\w-]+)\{[^}]*font-weight:\s*(?:700|800|900|bold)"
);
pattern!(BOLD_STYLE, r"font-weight:\s*(?:700|bold)");
pattern!(PLAIN_START, r"^(\d+(?:\.\d+)?)s?$");
pattern!(CLOCK_START, r"^(?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?$");
pattern!(REVIEW_HOST, r"^feedback\.spheceo\.com$|^feedback\.[\w.-]+$");
pattern!(REVIEW_PATH, r"^/r/([\w-]{16,64})/?$");
pattern!(TRELLO_PATH, r"^/c/[a-zA-Z0-9]+(?:/|$)");
pattern!(SOURCE_URL, r#"https?://[^\s<>"\]]+"#);
pattern!(
    CASE_HEADING,
    r"(?i)^\s*[-*#\s]*case\s*(?:#|no\.?\s*)?(\d+)\b"
);
pattern!(
    CASE_AHEAD,
    r"(?i)^(?:case\s*(?:#|no\.?\s*)?\d+\s*[:(\[]|reuse:?\s+https?:)"
);
pattern!(SAYS_REUSE, r"(?i)\bre-?use(?:d)?\b");
pattern!(
    OTHER_FIELD,
    r"(?i)^\s*[-*#\s]*(?:thumb(?:nail)?|titles?|reference|footage|article|source|video|script)\s*:"
);
pattern!(SECTION_LINE, r"^\s*#{1,6}\s|^[^:]{1,40}:\s*$");
pattern!(MARKDOWN_LABEL, r"\[([^\]]+)\]\(\s*$");
pattern!(REUSE_ANYWHERE, r"(?i)\bre-?use\b");
pattern!(
    REFERENCE_LABEL,
    r"(?i)^(?:\s*(?:thumbnail|thumb|cover)\b|\s*reference\b)"
);
pattern!(
    REFERENCE_NAME,
    r"(?i)\b(?:thumb(?:nail)?|cover)\b|^\s*reference\b"
);
pattern!(COMMENT_MARKER, r"\[\[[a-z]{1,3}\]\]\(#cmnt\d+\)");
pattern!(MARKDOWN_ESCAPE, r"\\([\\\[\]()*_!#+\-.`>~|{}])");
pattern!(MARKDOWN_LINK, r"\[([^\]]+)\]\((https?://[^)\s]+)\)");
pattern!(BARE_URL, r"\bhttps?://[^\s)\]]+");

fn is(pattern: &Pattern, text: &str) -> bool {
    pattern.as_ref().is_some_and(|re| re.is_match(text))
}

fn group(pattern: &Pattern, text: &str) -> Option<String> {
    pattern
        .as_ref()?
        .captures(text)?
        .get(1)
        .map(|found| found.as_str().to_owned())
}

fn replace(pattern: &Pattern, text: &str, with: &str) -> String {
    match pattern.as_ref() {
        Some(re) => re.replace_all(text, with).into_owned(),
        None => text.to_owned(),
    }
}

fn chars_of(text: &str) -> Vec<char> {
    text.chars().collect()
}

fn cut(text: &[char], from: usize, to: usize) -> String {
    text.get(from.min(text.len())..to.min(text.len()).max(from.min(text.len())))
        .unwrap_or(&[])
        .iter()
        .collect()
}

/// A number as JSON gives it: whole numbers without a fraction, as the Bun server's.
pub fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        #[allow(clippy::cast_possible_truncation)]
        let whole = value as i64;
        json!(whole)
    } else {
        json!(value)
    }
}

// ---------------------------------------------------------------------------
// Links.

/// The label of a block that plays one case of a finished video of ours.
pub fn reuse_case_label(number: u64) -> String {
    format!("Reuse (case {number})")
}

/// The case a block's label plays of a finished video, or `None`.
pub fn reuse_case_of(label: &str) -> Option<u64> {
    label
        .strip_prefix("Reuse (case ")?
        .strip_suffix(')')
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))?
        .parse()
        .ok()
}

pub fn reused_label(label: &str) -> bool {
    label == REUSE || reuse_case_of(label).is_some()
}

fn id_chars(text: &str) -> String {
    text.chars()
        .take_while(|char| char.is_ascii_alphanumeric() || *char == '_' || *char == '-')
        .collect()
}

/// The document id in a Google Docs link.
pub fn doc_id(url: &str) -> Option<String> {
    let at = url.find("/document/d/")?;
    let id = id_chars(url.get(at + "/document/d/".len()..)?);
    (id.len() > 10).then_some(id)
}

/// The file id in a Google Drive link (`/file/d/ID/…`, `open?id=ID`, `uc?id=ID`).
pub fn drive_file_id(url: &str) -> Option<String> {
    if !url.contains("drive.google.com") && !url.contains("drive.usercontent.google.com") {
        return None;
    }
    let id = match url.find("/file/d/") {
        Some(at) => id_chars(url.get(at + "/file/d/".len()..)?),
        None => id_chars(&query(url, "id")?),
    };
    (id.len() > 10).then_some(id)
}

/// A query parameter's raw value; it runs to the next `&` (Docs leaves the `?` inside `q=` unescaped).
pub fn query(url: &str, key: &str) -> Option<String> {
    let question = url.find('?')?;
    let search = url.get(question + 1..)?.split('#').next().unwrap_or("");
    let needle = format!("{key}=");
    let mut from = 0;
    loop {
        let at = from + search.get(from..)?.find(&needle)?;
        let before = at
            .checked_sub(1)
            .and_then(|before| search.as_bytes().get(before));
        if before.is_none() || before == Some(&b'&') || before == Some(&b'?') {
            return search
                .get(at + needle.len()..)
                .map(|value| value.split('&').next().unwrap_or("").to_owned());
        }
        from = at + 1;
    }
}

/// `%xx` escapes decoded byte by byte (a `%` not followed by two hex digits stays).
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let decoded = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok())
            .filter(|_| bytes.len() > at + 2);
        match decoded {
            Some(decoded) => {
                out.push(decoded);
                at += 3;
            }
            None => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parsed_url(url: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(url).ok()
}

/// A finished video's review code (feedback.spheceo.com/r/<code>), else `None`.
pub fn review_code(url: &str) -> Option<String> {
    let parsed = parsed_url(url)?;
    let host = parsed.host_str()?.to_lowercase();
    if !is(&REVIEW_HOST, &host) {
        return None;
    }
    group(&REVIEW_PATH, parsed.path())
}

const POST_SITES: [&str; 14] = [
    "instagram.com",
    "x.com",
    "twitter.com",
    "tiktok.com",
    "reddit.com",
    "v.redd.it",
    "facebook.com",
    "fb.watch",
    "streamable.com",
    "vimeo.com",
    "dailymotion.com",
    "rumble.com",
    "twitch.tv",
    "kick.com",
];

pub(super) fn post_site(url: &str) -> Option<&'static str> {
    let parsed = parsed_url(url)?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_lowercase();
    let host = ["www.", "m.", "mobile.", "old.", "vm."]
        .iter()
        .find_map(|prefix| host.strip_prefix(prefix))
        .unwrap_or(&host)
        .to_owned();
    POST_SITES
        .iter()
        .find(|site| host == **site || host.ends_with(&format!(".{site}")))
        .copied()
}

/// A post's link without its tracking, else `None` when it isn't a post.
pub(super) fn post_canonical(url: &str) -> Option<String> {
    post_site(url)?;
    let mut parsed = parsed_url(url)?;
    let keep = parsed
        .query_pairs()
        .find(|(name, _)| name == "img_index")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()));
    match keep {
        Some(index) => parsed.set_query(Some(&format!("img_index={index}"))),
        None => parsed.set_query(None),
    }
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

/// A post's script file, else `None`.
pub fn post_file(url: &str) -> Option<String> {
    post_canonical(url).map(|link| {
        format!(
            "{POST}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(link)
        )
    })
}

/// The link of a post's script file, else `None`.
pub fn post_url(file: &str) -> Option<String> {
    let encoded = file.strip_prefix(POST)?;
    if encoded.is_empty()
        || !encoded
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .ok()?;
    let link = String::from_utf8(bytes).ok()?;
    post_site(&link).map(|_| link)
}

/// The script file a footage link names: a Drive file id, `youtube:<id>`, a post, or a finished video's review.
pub fn footage_file(url: &str) -> Option<String> {
    if let Some(code) = review_code(url) {
        return Some(format!("{FINISHED_LINK}{code}"));
    }
    drive_file_id(url)
        .or_else(|| super::sources::video_id(url).map(|id| format!("youtube:{id}")))
        .or_else(|| post_file(url))
}

/// A YouTube `t` (`86`, `86s`, `1m26s`, `1h2m3s`) in seconds.
fn youtube_start(t: &str) -> Option<f64> {
    if let Some(plain) = group(&PLAIN_START, t) {
        return plain.parse().ok();
    }
    if t.is_empty() {
        return None;
    }
    let parts = CLOCK_START.as_ref()?.captures(t)?;
    let part = |at: usize| -> f64 {
        parts
            .get(at)
            .and_then(|found| found.as_str().parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    Some(part(1) * 3600.0 + part(2) * 60.0 + part(3))
}

/// A link's `t=` in seconds: Drive's `91.506`, YouTube's `86`, `86s` or `1m26s`.
fn link_start(url: &str) -> Option<f64> {
    let t = query(url, "t")?;
    if super::sources::video_id(url).is_some() {
        youtube_start(&t)
    } else {
        t.trim_end_matches('s').parse::<f64>().ok()
    }
}

// ---------------------------------------------------------------------------
// The Doc's HTML.

/// One paragraph of the Doc: its text, which ranges of it link where, and the comment markers at their offsets.
#[derive(Clone, Debug, Default)]
struct Para {
    text: Vec<char>,
    links: Vec<(usize, usize, String)>,
    refs: Vec<(usize, String)>,
    /// A Doc heading (Heading 1–6).
    heading: bool,
    /// How many of its letters are bold.
    bold: usize,
}

impl Para {
    fn string(&self) -> String {
        self.text.iter().collect()
    }
}

/// An attribute's raw value in a tag (` name="…"`).
pub(crate) fn attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let rest = tag.get(tag.find(&needle)? + needle.len()..)?;
    rest.get(..rest.find('"')?).map(str::to_owned)
}

/// Docs wraps links as google.com/url?q=<target>.
fn unwrap_google_redirect(href: &str) -> String {
    if href.contains("google.com/url?") {
        if let Some(target) = query(href, "q") {
            return percent_decode(&target);
        }
    }
    href.to_owned()
}

fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" | "rsquo" | "lsquo" => "'",
        "nbsp" => " ",
        "ldquo" | "rdquo" => "\"",
        "ndash" => "–",
        "mdash" => "—",
        "hellip" => "…",
        _ => return None,
    })
}

pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(rest.get(..amp).unwrap_or(""));
        let after = rest.get(amp + 1..).unwrap_or("");
        let Some(semi) = after.find(';').filter(|semi| *semi < 11) else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = after.get(..semi).unwrap_or("");
        let tail = after.get(semi + 1..).unwrap_or("");
        let decoded = named_entity(entity).map(str::to_owned).or_else(|| {
            let code = entity
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .and_then(|decimal| decimal.parse::<u32>().ok())
                });
            code.and_then(char::from_u32)
                .map(|char| if char == '\u{a0}' { ' ' } else { char }.to_string())
        });
        match decoded {
            Some(decoded) => {
                out.push_str(&decoded);
                rest = tail;
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Google Docs' HTML export: its title, paragraphs, links, and the comments at the end.
fn read_html(html: &str) -> (String, Vec<Para>, HashMap<String, String>) {
    let mut title = String::new();
    let mut paras: Vec<Para> = Vec::new();
    let mut comments: HashMap<String, String> = HashMap::new();
    let mut current: Option<Para> = None;
    let mut link: Option<(usize, String)> = None;
    let mut marker = false;
    let mut comment: Option<String> = None;
    let mut in_title = false;
    let mut hidden = false;
    let mut style = String::new();
    let mut bold_classes: Option<HashSet<String>> = None;
    let mut spans: Vec<bool> = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(open) = rest.strip_prefix('<') {
            let (tag, after) = match open.find('>') {
                Some(close) => (
                    open.get(..close).unwrap_or(""),
                    open.get(close + 1..).unwrap_or(""),
                ),
                None => (open, ""),
            };
            rest = after;
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_lowercase();
            match name.as_str() {
                "title" => in_title = !closing,
                "style" | "script" => hidden = !closing,
                "span" => {
                    if closing {
                        spans.pop();
                    } else {
                        let classes = bold_classes.get_or_insert_with(|| {
                            BOLD_CLASS
                                .as_ref()
                                .map(|re| {
                                    re.captures_iter(&style)
                                        .filter_map(|found| {
                                            found.get(1).map(|name| name.as_str().to_owned())
                                        })
                                        .collect()
                                })
                                .unwrap_or_default()
                        });
                        let class = attribute(tag, "class").unwrap_or_default();
                        let bold = class.split_whitespace().any(|name| classes.contains(name))
                            || is(&BOLD_STYLE, &attribute(tag, "style").unwrap_or_default());
                        spans.push(bold);
                    }
                }
                "p" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    if let Some(para) = current.take() {
                        match &comment {
                            Some(id) => comments.entry(id.clone()).or_default().push('\n'),
                            None => paras.push(para),
                        }
                    }
                    if !closing {
                        current = Some(Para {
                            heading: name.starts_with('h'),
                            ..Para::default()
                        });
                    }
                }
                "br" => {
                    if let Some(para) = current.as_mut() {
                        para.text.push('\n');
                    }
                }
                "a" => {
                    if closing {
                        if marker {
                            marker = false;
                        } else if let (Some((start, href)), Some(para)) =
                            (link.take(), current.as_mut())
                        {
                            let end = para.text.len();
                            para.links.push((start, end, href));
                        }
                    } else {
                        let href = attribute(tag, "href").map(|href| decode_entities(&href));
                        let id = attribute(tag, "id");
                        match (href, id) {
                            (Some(href), Some(id)) if href.starts_with("#cmnt_ref") => {
                                comment = Some(id);
                                marker = true;
                            }
                            (Some(href), Some(_)) if href.starts_with("#cmnt") => {
                                if let Some(para) = current.as_mut() {
                                    let at = para.text.len();
                                    para.refs
                                        .push((at, href.trim_start_matches('#').to_owned()));
                                }
                                marker = true;
                            }
                            (Some(href), _) if !href.starts_with('#') => {
                                let start = current.as_ref().map_or(0, |para| para.text.len());
                                link = Some((start, unwrap_google_redirect(&href)));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let raw = rest.get(..end).unwrap_or("");
            rest = rest.get(end..).unwrap_or("");
            let text = decode_entities(raw);
            if hidden {
                style.push_str(&text);
                continue;
            }
            if marker {
                continue;
            }
            if in_title {
                title.push_str(&text);
            } else if let Some(id) = &comment {
                comments.entry(id.clone()).or_default().push_str(&text);
            } else if let Some(para) = current.as_mut() {
                para.text.extend(text.chars());
                if spans.last() == Some(&true) {
                    para.bold += text.chars().filter(|char| char.is_alphabetic()).count();
                }
            }
        }
    }
    if let (Some(para), None) = (current, &comment) {
        paras.push(para);
    }
    (title.trim().to_owned(), paras, comments)
}

// ---------------------------------------------------------------------------
// Ranges.

/// A "mm:ss - mm:ss" (or h:mm:ss) range in text: its span (in characters) and seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub start: usize,
    pub end: usize,
    pub from: f64,
    pub to: f64,
}

fn digit_at(text: &[char], at: usize) -> bool {
    text.get(at).is_some_and(char::is_ascii_digit)
}

fn count_digits(text: &[char], from: usize) -> usize {
    let mut count = 0;
    while digit_at(text, from + count) {
        count += 1;
    }
    count
}

/// "m:ss" / "mm:ss" / "h:mm:ss" at `at`: (seconds, characters used).
fn timestamp(text: &[char], at: usize) -> Option<(f64, usize)> {
    let mut parts: Vec<u32> = Vec::new();
    let mut used = 0;
    loop {
        let digits = count_digits(text, at + used);
        if digits == 0 || digits > 2 || (!parts.is_empty() && digits != 2) {
            return None;
        }
        parts.push(cut(text, at + used, at + used + digits).parse().ok()?);
        used += digits;
        if parts.len() < 3 && text.get(at + used) == Some(&':') && digit_at(text, at + used + 1) {
            used += 1;
        } else {
            break;
        }
    }
    if parts.len() < 2 || parts.iter().skip(1).any(|part| *part >= 60) {
        return None;
    }
    Some((
        f64::from(parts.iter().fold(0, |total, part| total * 60 + part)),
        used,
    ))
}

const DASHES: [char; 6] = ['-', '–', '—', '‑', '‐', '−'];

/// Every range in a paragraph.
pub fn find_ranges_in(text: &[char]) -> Vec<Range> {
    let mut ranges = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let Some(start) = (at..text.len()).find(|index| digit_at(text, *index)) else {
            break;
        };
        let before = start.checked_sub(1).and_then(|before| text.get(before));
        let after_digit = before.is_some_and(|char| char.is_ascii_digit() || *char == ':');
        let first = if after_digit {
            None
        } else {
            timestamp(text, start)
        };
        if let Some((from, used)) = first {
            let mut cursor = start + used;
            let skip = |cursor: &mut usize| {
                while text.get(*cursor).is_some_and(|char| char.is_whitespace()) {
                    *cursor += 1;
                }
            };
            skip(&mut cursor);
            if text.get(cursor).is_some_and(|char| DASHES.contains(char)) {
                cursor += 1;
                skip(&mut cursor);
                if let Some((to, used)) = timestamp(text, cursor) {
                    let end = cursor + used;
                    if to > from {
                        ranges.push(Range {
                            start,
                            end,
                            from,
                            to,
                        });
                    }
                    at = end;
                    continue;
                }
            }
        }
        at = start + count_digits(text, start).max(1);
    }
    ranges
}

/// Every range in some text.
pub fn find_ranges(text: &str) -> Vec<Range> {
    find_ranges_in(&chars_of(text))
}

/// Each line's whitespace made single, blank lines dropped, the whole trimmed.
pub fn collapse(text: &str) -> String {
    let mut out = String::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if index > 0 && !line.is_empty() && !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out.trim().to_owned()
}

/// The comments on a stretch of text, minus resolved ones: a reply of "fixed"/"done" closes the note before it.
fn notes(refs: &[(usize, String)], comments: &HashMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, id) in refs {
        let Some(raw) = comments.get(id) else {
            continue;
        };
        let text = collapse(raw);
        if text.is_empty() {
            continue;
        }
        let lower = text.to_ascii_lowercase();
        let lower = lower.trim_end_matches(['.', '!']);
        if ["fixed", "done", "resolved", "ok", "okay"].contains(&lower) {
            out.pop();
        } else {
            out.push(text);
        }
    }
    out
}

/// A note naming another script (any Google Doc link): the Doc's id.
pub fn case_script(note: &str) -> Option<String> {
    if let Some(reuse) = group(&REUSE_NOTE, note) {
        if footage_file(&reuse).is_some() {
            return None;
        }
    }
    let link = DOC_LINK.as_ref()?.find(note)?;
    doc_id(link.as_str())
}

/// The narration in text beside ranges in one paragraph: words, not the brackets and pluses between ranges.
fn beside_ranges(text: &str) -> Option<String> {
    let words = WORD.as_ref().map_or(0, |re| re.find_iter(text).count());
    if words < 3 {
        return None;
    }
    let cleaned = replace(
        &TRAILING_JOINS,
        &replace(&LEADING_JOINS, &collapse(text), ""),
        "",
    );
    (!cleaned.is_empty()).then_some(cleaned)
}

/// The kind of video a script's heading names ("COURT …", "INTERRO …"), else `None`.
pub fn header_style(heading: &str) -> Option<&'static str> {
    let word = group(&HEADER_WORD, heading)?.to_uppercase();
    Some(match word.as_str() {
        "COURT" | "COURTROOM" => "courtroom",
        "INTERRO" | "INTERROGATION" => "interrogation",
        "FOIA" | "BODYCAM" | "BWC" => "bodycam",
        "SHORT" | "SHORTS" => "shorts",
        _ => return None,
    })
}

fn has_word_char(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

/// A paragraph's words with its Doc links' text taken out: `None` when what's left is only a label.
fn without_doc_links(text: &[char], links: &[(usize, usize, String)]) -> Option<String> {
    let mut docs: Vec<&(usize, usize, String)> = links
        .iter()
        .filter(|(_, _, url)| doc_id(url).is_some() && footage_file(url).is_none())
        .collect();
    if docs.is_empty() {
        return Some(collapse(&text.iter().collect::<String>()));
    }
    docs.sort_by_key(|(start, _, _)| *start);
    let mut kept = String::new();
    let mut at = 0;
    for (start, end, _) in docs {
        kept.push_str(&cut(text, at, *start));
        at = at.max(*end);
    }
    kept.push_str(&cut(text, at, text.len()));
    let kept = replace(&DOC_URL, &collapse(&kept), "").trim().to_owned();
    let words = kept
        .split_whitespace()
        .filter(|word| has_word_char(word))
        .count();
    (words >= 5 && !is(&LABEL_END, &kept)).then_some(kept)
}

/// A paragraph of narration: a sentence of eight words or more, ended as one.
fn prose(text: &str) -> bool {
    text.split_whitespace()
        .filter(|word| word.chars().any(char::is_alphabetic))
        .count()
        >= 8
        && is(&SENTENCE_END, text)
}

/// A chapter title on its own line: a Doc heading, or a short line all in bold that doesn't end as a sentence.
fn chapter_title(para: &Para, text: &str) -> bool {
    let letters = text.chars().filter(|char| char.is_alphabetic()).count();
    if letters == 0 || text.split_whitespace().count() > 12 || is(&SENTENCE_END, text) {
        return false;
    }
    para.heading || para.bold >= letters
}

/// A "(Reuse)" link in a paragraph: where it was, what it plays, and the case its comment names.
#[derive(Clone, Debug)]
struct ReuseLink {
    at: usize,
    url: String,
    file: String,
    case: Option<u64>,
    note: Option<String>,
}

/// Takes a paragraph's "(Reuse)" links out of it (blanked, so the offsets of what's left hold), each given the
/// "Case N" comment nearest it.
fn take_reuse_links(para: &mut Para, comments: &HashMap<String, String>) -> VecDeque<ReuseLink> {
    let found: Vec<usize> = para
        .links
        .iter()
        .enumerate()
        .filter(|(_, (start, end, url))| {
            is(&REUSE_WORD, cut(&para.text, *start, *end).trim()) && footage_file(url).is_some()
        })
        .map(|(index, _)| index)
        .collect();
    if found.is_empty() {
        return VecDeque::new();
    }
    let spans: Vec<(usize, usize, String)> = found
        .iter()
        .filter_map(|index| para.links.get(*index).cloned())
        .collect();
    let blank = |text: &mut Vec<char>, from: usize, to: usize| {
        for at in from..to {
            if let Some(char) = text.get_mut(at) {
                *char = ' ';
            }
        }
    };
    let mut text = para.text.clone();
    for (start, end, _) in &spans {
        blank(&mut text, *start, *end);
        let mut before = start.checked_sub(1);
        while let Some(at) =
            before.filter(|at| text.get(*at).is_some_and(|char| char.is_whitespace()))
        {
            before = at.checked_sub(1);
        }
        let mut after = *end;
        while text.get(after).is_some_and(|char| char.is_whitespace()) {
            after += 1;
        }
        if let Some(before) = before {
            if text.get(before) == Some(&'(') && text.get(after) == Some(&')') {
                blank(&mut text, before, before + 1);
                blank(&mut text, after, after + 1);
            }
        }
    }
    para.text = text;
    para.links = para
        .links
        .iter()
        .enumerate()
        .filter(|(index, _)| !found.contains(index))
        .map(|(_, link)| link.clone())
        .collect();
    let mut out: Vec<ReuseLink> = spans
        .iter()
        .map(|(start, _, url)| ReuseLink {
            at: *start,
            url: url.clone(),
            file: footage_file(url).unwrap_or_default(),
            case: None,
            note: None,
        })
        .collect();
    let distance = |at: usize, (start, end, _): &(usize, usize, String)| {
        if at < *start {
            start - at
        } else if at > *end {
            at - end
        } else {
            0
        }
    };
    let mut best: HashMap<usize, (usize, usize, u64, String)> = HashMap::new();
    for (ref_index, (at, id)) in para.refs.iter().enumerate() {
        let collapsed = collapse(comments.get(id).map_or("", String::as_str));
        let note = collapsed.split('\n').next().unwrap_or("").trim().to_owned();
        if note.contains("http:") || note.contains("https:") {
            continue;
        }
        let Some(number) =
            group(&CASE_COMMENT, &note).and_then(|digits| digits.parse::<u64>().ok())
        else {
            continue;
        };
        let mut nearest = 0;
        for (index, link) in spans.iter().enumerate() {
            if let Some(held) = spans.get(nearest) {
                if distance(*at, link) < distance(*at, held) {
                    nearest = index;
                }
            }
        }
        let far = spans
            .get(nearest)
            .map_or(usize::MAX, |link| distance(*at, link));
        if best.get(&nearest).is_none_or(|held| far < held.1) {
            best.insert(nearest, (ref_index, far, number, note));
        }
    }
    let mut taken: HashSet<usize> = HashSet::new();
    for (index, (ref_index, _, number, note)) in best {
        if let Some(link) = out.get_mut(index) {
            link.case = Some(number);
            link.note = Some(note);
        }
        taken.insert(ref_index);
    }
    para.refs = para
        .refs
        .iter()
        .enumerate()
        .filter(|(index, _)| !taken.contains(index))
        .map(|(_, one)| one.clone())
        .collect();
    out.into()
}

fn footage(
    url: &str,
    file: &str,
    start: f64,
    end: f64,
    label: &str,
    notes: Vec<String>,
) -> ScriptBlock {
    ScriptBlock::Footage {
        url: url.to_owned(),
        file: file.to_owned(),
        start,
        end,
        label: label.to_owned(),
        notes,
        comments: Vec::new(),
        media: None,
        media_start: None,
        words: None,
        cut: None,
        clip: None,
        origin: None,
    }
}

fn notes_of(block: &ScriptBlock) -> &[String] {
    match block {
        ScriptBlock::Footage { notes, .. } | ScriptBlock::Narration { notes, .. } => notes,
    }
}

fn notes_mut(block: &mut ScriptBlock) -> &mut Vec<String> {
    match block {
        ScriptBlock::Footage { notes, .. } | ScriptBlock::Narration { notes, .. } => notes,
    }
}

fn is_footage(block: &ScriptBlock) -> bool {
    matches!(block, ScriptBlock::Footage { .. })
}

/// What a script holds, read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parsed {
    pub title: String,
    pub blocks: Vec<ScriptBlock>,
    /// Other case scripts (`join_cases` reads them in): each Doc goes after block `after`.
    pub cases: Vec<(usize, String)>,
    /// The reused scripts read in: `{doc, title?, footage}`.
    pub reused: Vec<Value>,
    /// Linked Docs left out, and why: `{doc, title?, why}`.
    pub skipped: Vec<Value>,
    /// The kind of video its heading names.
    pub style: Option<&'static str>,
    /// Its first line, as written.
    pub heading: Option<String>,
    /// A Trello card's own script, followed: `{title, covered, cases, url?}`.
    pub card_script: Option<Value>,
    /// Links left out as the same source as one before them (#201): `{url, sameAs}`.
    pub dropped: Vec<Value>,
}

/// The blocks as `parse` builds them: narration run on, chapter titles and comments carried to what's next.
#[derive(Default)]
struct Builder {
    blocks: Vec<ScriptBlock>,
    cases: Vec<(usize, String)>,
    started: bool,
    pending: Vec<String>,
    case_break: bool,
    unbound: Vec<String>,
}

impl Builder {
    fn take(&mut self, found: Vec<String>) -> Vec<String> {
        let mut all = std::mem::take(&mut self.pending);
        all.extend(found);
        all
    }

    /// "Reuse: <link>" on a narration: a finished video plays after it, whole.
    fn reuse(&mut self, found: &[String]) {
        for note in found {
            let Some(link) = group(&REUSE_NOTE, note) else {
                continue;
            };
            if let Some(file) = footage_file(&link) {
                self.blocks
                    .push(footage(&link, &file, 0.0, 1.0, REUSE, vec![note.clone()]));
            }
        }
    }

    /// A narration's "(Reuse)" links before `offset`: each video plays after it, whole or the case named.
    fn reuse_after(&mut self, due: &mut VecDeque<ReuseLink>, offset: usize) {
        while due.front().is_some_and(|link| link.at < offset) {
            let Some(link) = due.pop_front() else {
                break;
            };
            let label = link.case.map_or_else(|| REUSE.to_owned(), reuse_case_label);
            self.blocks.push(footage(
                &link.url,
                &link.file,
                0.0,
                1.0,
                &label,
                link.note.into_iter().collect(),
            ));
        }
    }

    fn case_notes(&mut self, found: &[String]) {
        for note in found {
            if let Some(doc) = case_script(note) {
                self.cases.push((self.blocks.len(), doc));
                self.case_break = true;
            }
        }
    }

    fn doc_links(&mut self, links: &[(usize, usize, String)]) {
        for (_, _, url) in links {
            let Some(doc) = doc_id(url) else {
                continue;
            };
            if footage_file(url).is_some() {
                continue;
            }
            if self
                .cases
                .last()
                .is_some_and(|(after, previous)| *previous == doc && *after == self.blocks.len())
            {
                continue;
            }
            self.cases.push((self.blocks.len(), doc));
            self.case_break = true;
        }
    }

    fn narrate(&mut self, text: String, given: Vec<String>, own: bool) {
        let titled = !self.pending.is_empty();
        let given = self.take(given);
        let own = own || titled;
        let mut found = Vec::new();
        if !self.unbound.is_empty() {
            found.push(format!(
                "No link given for {}: choose those moments from the story's own footage",
                self.unbound.join(" + ")
            ));
        }
        found.extend(given);
        self.unbound.clear();
        let after = std::mem::take(&mut self.case_break);
        if !own && !after {
            if let Some(ScriptBlock::Narration {
                text: previous,
                notes,
                ..
            }) = self.blocks.last_mut()
            {
                previous.push_str("\n\n");
                previous.push_str(&text);
                notes.extend(found);
                return;
            }
        }
        self.blocks.push(ScriptBlock::Narration {
            text,
            notes: found,
            comments: Vec::new(),
            clip: None,
            voiceover: None,
            origin: None,
        });
    }
}

fn label_of(text: &[char], range: &Range) -> String {
    collapse(&cut(text, range.start, range.end)).replace(['‑', '–', '—'], "-")
}

/// Reads a script Doc's HTML export into footage ranges and narration.
pub fn parse(html: &str) -> Parsed {
    let (title, mut paras, comments) = read_html(html);
    let mut reuse_links: Vec<VecDeque<ReuseLink>> = paras
        .iter_mut()
        .map(|para| take_reuse_links(para, &comments))
        .collect();
    let heading = paras.iter().find(|para| {
        let text = para.string();
        !collapse(&text).is_empty()
            && find_ranges_in(&para.text).is_empty()
            && three_letters(&para.text)
    });
    let first = heading
        .map(|para| collapse(&para.string()))
        .unwrap_or_default();
    let style = heading.and_then(|_| header_style(&first));
    // A range without its own link belongs to the last linked file (or the only one).
    let mut files: Vec<(String, String)> = Vec::new();
    for para in &paras {
        if is(&RECORDING_LINE, &collapse(&para.string())) {
            continue;
        }
        for (_, _, url) in &para.links {
            if let Some(id) = footage_file(url) {
                if post_url(&id).is_none() {
                    files.push((url.clone(), id));
                }
            }
        }
    }
    let distinct: HashSet<&String> = files.iter().map(|(_, id)| id).collect();
    let mut last: Option<(String, String)> = if distinct.len() == 1 {
        files.first().cloned()
    } else {
        None
    };
    let mut b = Builder::default();
    let mut recording: Option<String> = None;
    for (index, para) in paras.iter().enumerate() {
        let mut empty = VecDeque::new();
        let due = reuse_links.get_mut(index).unwrap_or(&mut empty);
        let text_string = para.string();
        let ranges = find_ranges_in(&para.text);
        if ranges.is_empty() {
            let text = collapse(&text_string);
            if is(&RECORDING_LINE, &text) {
                if let Some(url) = para
                    .links
                    .iter()
                    .chain(bare_links(&text).iter())
                    .find_map(|(_, _, url)| drive_file_id(url).map(|_| url.clone()))
                {
                    recording = Some(url);
                    continue;
                }
            }
            if !b.started && prose(&text) && !chapter_title(para, &text) {
                b.started = true;
            }
            let meta = is(&META_LINE, &text);
            if b.started && !text.is_empty() && (meta || chapter_title(para, &text)) {
                if !meta {
                    b.pending.push(format!("{CHAPTER_NOTE}{text}"));
                }
                b.pending.extend(notes(&para.refs, &comments));
                b.doc_links(&para.links);
                continue;
            }
            if text.is_empty() || !b.started || !has_word_char(&text) {
                if b.started || b.blocks.is_empty() {
                    b.doc_links(&para.links);
                    b.case_notes(&notes(&para.refs, &comments));
                }
                if b.started {
                    b.reuse_after(due, usize::MAX);
                }
                continue;
            }
            let found = notes(&para.refs, &comments);
            // A post's link is never voiced: the post plays where it's linked.
            let post_links: Vec<(usize, usize, String, String)> = para
                .links
                .iter()
                .filter_map(|(start, end, url)| {
                    post_file(url).map(|file| (*start, *end, url.clone(), file))
                })
                .collect();
            let mut said = para.text.clone();
            for (start, end, _, _) in &post_links {
                for at in *start..*end {
                    if let Some(char) = said.get_mut(at) {
                        *char = ' ';
                    }
                }
            }
            let said_text: String = said.iter().collect();
            let said_text = match ANY_URL.as_ref() {
                Some(re) => re
                    .replace_all(&said_text, |found: &regex::Captures| {
                        let url = found.get(0).map_or("", |one| one.as_str());
                        if post_file(url).is_some() {
                            " ".repeat(url.chars().count())
                        } else {
                            url.to_owned()
                        }
                    })
                    .into_owned(),
                None => said_text,
            };
            let spoken = if has_word_char(&said_text) {
                without_doc_links(&chars_of(&said_text), &para.links)
            } else {
                None
            };
            if let Some(spoken) = &spoken {
                b.narrate(spoken.clone(), found.clone(), false);
            }
            for (_, _, url, file) in &post_links {
                let given = if spoken.is_none() {
                    found.clone()
                } else {
                    Vec::new()
                };
                b.blocks
                    .push(footage(url, file, 0.0, 1.0, WHOLE_SOURCE, given));
            }
            b.reuse_after(due, usize::MAX);
            b.reuse(&found);
            b.case_notes(&found);
            b.doc_links(&para.links);
            continue;
        }
        // Narration written on from the ranges in the same paragraph: before, between and after them.
        let started = b.started;
        let said = |from: usize, to: usize| {
            if started {
                beside_ranges(&cut(&para.text, from, to))
            } else {
                None
            }
        };
        let gaps: Vec<Option<String>> = ranges
            .iter()
            .enumerate()
            .map(|(at, range)| {
                let from = at
                    .checked_sub(1)
                    .and_then(|before| ranges.get(before))
                    .map_or(0, |before| before.end);
                said(from, range.start)
            })
            .collect();
        let tail = ranges
            .last()
            .and_then(|range| said(range.end, para.text.len()));
        b.started = true;
        let docs_here: Vec<(usize, usize, String)> = para
            .links
            .iter()
            .filter(|(_, _, url)| doc_id(url).is_some() && footage_file(url).is_none())
            .cloned()
            .collect();
        let mut doc_at = 0;
        let docs_before = |b: &mut Builder, doc_at: &mut usize, offset: usize| {
            let mut due = Vec::new();
            while let Some(link) = docs_here.get(*doc_at).filter(|link| link.0 < offset) {
                due.push(link.clone());
                *doc_at += 1;
            }
            b.doc_links(&due);
        };
        for (at, range) in ranges.iter().enumerate() {
            docs_before(&mut b, &mut doc_at, range.start);
            let gap = gaps.get(at).cloned().flatten();
            let gap_from = at
                .checked_sub(1)
                .and_then(|before| ranges.get(before))
                .map_or(0, |before| before.end);
            if let Some(gap) = &gap {
                let refs: Vec<(usize, String)> = para
                    .refs
                    .iter()
                    .filter(|(offset, _)| *offset >= gap_from && *offset < range.start)
                    .cloned()
                    .collect();
                b.narrate(gap.clone(), notes(&refs, &comments), true);
            }
            b.reuse_after(due, range.start);
            let linked = para.links.iter().find_map(|(start, end, url)| {
                (*start < range.end && *end > range.start)
                    .then(|| footage_file(url).map(|id| (url.clone(), id)))
                    .flatten()
            });
            let Some((url, file)) = linked.or_else(|| last.clone()) else {
                b.unbound.push(format!("({})", label_of(&para.text, range)));
                continue;
            };
            last = Some((url.clone(), file.clone()));
            // The link's ?t= is the exact start (the text rounds to the second).
            let start = link_start(&url)
                .filter(|exact| (exact - range.from).abs() <= 2.0)
                .unwrap_or(range.from);
            let next = if at + 1 < ranges.len() {
                if gaps.get(at + 1).cloned().flatten().is_some() {
                    range.end
                } else {
                    ranges.get(at + 1).map_or(usize::MAX, |next| next.start)
                }
            } else if tail.is_some() {
                range.end
            } else {
                usize::MAX
            };
            let from = if at == 0 && gap.is_none() {
                0
            } else {
                range.start
            };
            let refs: Vec<(usize, String)> = para
                .refs
                .iter()
                .filter(|(offset, _)| *offset >= from && *offset < next)
                .cloned()
                .collect();
            let range_notes = notes(&refs, &comments);
            let reused_here: Vec<String> = range_notes
                .iter()
                .filter(|note| case_script(note).is_some())
                .cloned()
                .collect();
            let words = cue_words(&range_notes);
            let mut block = footage(
                &url,
                &file,
                start,
                range.to.max(start + 0.1),
                &label_of(&para.text, range),
                b.take(range_notes),
            );
            if let ScriptBlock::Footage { words: cue, .. } = &mut block {
                *cue = words;
            }
            b.blocks.push(block);
            b.case_notes(&reused_here);
        }
        if let (Some(tail), Some(last_range)) = (tail, ranges.last()) {
            let refs: Vec<(usize, String)> = para
                .refs
                .iter()
                .filter(|(offset, _)| *offset >= last_range.end)
                .cloned()
                .collect();
            let found = notes(&refs, &comments);
            b.narrate(tail, found.clone(), true);
            b.reuse(&found);
            b.case_notes(&found);
        }
        b.reuse_after(due, usize::MAX);
        docs_before(&mut b, &mut doc_at, usize::MAX);
    }
    // A title or comment after the last line stays with the last block.
    if !b.pending.is_empty() {
        let left: Vec<String> = b
            .take(Vec::new())
            .into_iter()
            .filter(|note| !note.starts_with(CHAPTER_NOTE))
            .collect();
        if let Some(block) = b.blocks.last_mut() {
            notes_mut(block).extend(left);
        }
    }
    if let Some(recording) = recording {
        if let Some(block) = b.blocks.iter_mut().find(|block| !is_footage(block)) {
            notes_mut(block).insert(0, format!("{RECORDING_NOTE}{recording}"));
        }
    }
    Parsed {
        title,
        blocks: b.blocks,
        cases: b.cases,
        style,
        heading: (!first.is_empty()).then_some(first),
        ..Parsed::default()
    }
}

fn three_letters(text: &[char]) -> bool {
    let mut run = 0;
    for char in text {
        if char.is_alphabetic() {
            run += 1;
            if run >= 3 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// The first and last words of a range's "first words....last words" comment, "first / last", or a quote.
pub fn cue_words(found: &[String]) -> Option<[String; 2]> {
    for note in found {
        if is(&QUOTED, note) {
            if let Some(said) = quote_cue(&note.replace(['"', '“', '”'], " ")) {
                return Some(said);
            }
        }
        let split = note
            .find(" / ")
            .map(|at| (at, 3))
            .or_else(|| note.find("..").map(|at| (at, 2)))
            .or_else(|| note.find('…').map(|at| (at, '…'.len_utf8())));
        let Some((at, width)) = split else {
            continue;
        };
        let left = note.get(..at).unwrap_or("").trim_end_matches('.');
        let right = note
            .get(at + width..)
            .unwrap_or("")
            .trim_start_matches(['.', '…'])
            .trim_end_matches(['.', '…']);
        let (Some(first), Some(last)) = (
            left.split_whitespace().next(),
            right.split_whitespace().last(),
        ) else {
            continue;
        };
        return Some([first.to_owned(), last.to_owned()]);
    }
    None
}

/// A quote's first and last words as a range's cue.
pub fn quote_cue(quote: &str) -> Option<[String; 2]> {
    let said = quote.replace('…', " ").replace("...", " ");
    let mut words = said.split_whitespace();
    let first = words.next()?;
    let last = words.last().unwrap_or(first);
    Some([first.to_owned(), last.to_owned()])
}

// ---------------------------------------------------------------------------
// Reading Docs.

async fn bounded_text(response: reqwest::Response) -> Result<String, String> {
    if response
        .content_length()
        .is_some_and(|length| length > DOC_MOST_BYTES as u64)
    {
        return Err("Maximum file size exceeded".to_owned());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| crate::service::words(&error))?;
    if bytes.len() > DOC_MOST_BYTES {
        return Err("Maximum file size exceeded".to_owned());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// What Google's API at `path` answers with the person's sign-in, through the relay; None when it isn't theirs to read.
pub async fn google(app: &App, path: &str) -> Option<reqwest::Response> {
    let headers = crate::google::signed(app).await.ok()?;
    app.google
        .http()
        .get(crate::google::through(app, &format!("{GOOGLE_API}{path}")))
        .headers(headers)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .ok()
        .filter(|answer| answer.status().is_success())
}

/// A Doc as the person's Google sign-in reads it (Drive's HTML export), through the relay's gateway.
async fn doc_signed_in(app: &App, id: &str) -> Option<(String, String)> {
    let encoded = super::encode(id);
    let about = google(
        app,
        &format!("drive/v3/files/{encoded}?fields=name&supportsAllDrives=true"),
    )
    .await?;
    let about: Value = serde_json::from_slice(&about.bytes().await.ok()?).ok()?;
    let name = super::store::text(&about, "name").to_owned();
    let export = google(
        app,
        &format!("drive/v3/files/{encoded}/export?mimeType=text/html"),
    )
    .await?;
    let body = bounded_text(export).await.ok()?;
    body.contains("<body").then_some((body, name))
}

/// A Content-Disposition's file name (`filename*=UTF-8''…`, else `filename="…"`).
pub fn disposition_name(value: &str) -> Option<String> {
    for part in value.split(';') {
        let part = part.trim();
        if let Some(encoded) = part.strip_prefix("filename*=") {
            let encoded = encoded.trim_matches('"');
            let name = encoded.split_once("''").map_or(encoded, |(_, name)| name);
            return Some(percent_decode(name));
        }
    }
    for part in value.split(';') {
        if let Some(name) = part.trim().strip_prefix("filename=") {
            return Some(name.trim_matches('"').to_owned());
        }
    }
    None
}

/// Fetches a Doc as HTML and its title: with the person's sign-in when it can see it, else as its public link.
pub async fn fetch_doc(app: &App, id: &str) -> Result<(String, String), String> {
    if let Some(signed) = doc_signed_in(app, id).await {
        return Ok(signed);
    }
    let url = format!("https://docs.google.com/document/d/{id}/export?format=html");
    let problem = "Couldn't read that Google Doc. Share it so anyone with the link can view, or copy all its text (⌘A, ⌘C in the Doc) and paste that here instead.";
    let response = match app.google.public_mock(&url)? {
        Some(mock)=>app.google.http().get(mock),
        None=>app.relay.http().get(&url),
    }
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| {
            "Couldn't reach Google Docs to read the script. Check the internet connection and try again.".to_owned()
        })?;
    let code = response.status().as_u16();
    let effective = response.url().to_string();
    let disposition = response
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = bounded_text(response).await.map_err(|_| {
        "Couldn't reach Google Docs to read the script. Check the internet connection and try again.".to_owned()
    })?;
    if code == 404 {
        return Err(format!("That Google Doc doesn't exist, or {THIS_MACHINE}'s Google account can't see it. Check the link, or copy all its text (⌘A, ⌘C in the Doc) and paste that here instead."));
    }
    if code == 429 || code >= 500 {
        return Err("Google Docs is busy right now. Try again in a minute.".to_owned());
    }
    if code != 200 || effective.contains("accounts.google.com") || !body.contains("<body") {
        return Err(problem.to_owned());
    }
    let mut title = disposition_name(&disposition).unwrap_or_default();
    while let Some(stem) = title.strip_suffix(".html") {
        title = stem.to_owned();
    }
    Ok((body, title))
}

type Joined<'a> = Pin<Box<dyn Future<Output = Result<Parsed, String>> + Send + 'a>>;

/// Reads the reused scripts a script links in, each where it was linked, at any depth.
pub fn join_cases<'a>(
    app: &'a App,
    mut parsed: Parsed,
    seen: HashSet<String>,
    depth: usize,
) -> Joined<'a> {
    Box::pin(async move {
        let cases = std::mem::take(&mut parsed.cases);
        let mut reused = std::mem::take(&mut parsed.reused);
        let mut skipped = std::mem::take(&mut parsed.skipped);
        for (after, doc) in cases.into_iter().rev() {
            if seen.contains(&doc) {
                skipped.insert(
                    0,
                    json!({"doc": doc, "why": "it links back to a script already in this one"}),
                );
                continue;
            }
            if depth >= REUSE_DEPTH {
                skipped.insert(0, json!({"doc": doc, "why": format!("reused scripts nest more than {REUSE_DEPTH} deep")}));
                continue;
            }
            let (html, doc_title) = fetch_doc(app, &doc).await.map_err(|error| {
                format!("Couldn't read the reused script https://docs.google.com/document/d/{doc}/edit: {error}")
            })?;
            let mut deeper = seen.clone();
            deeper.insert(doc.clone());
            let inner = join_cases(app, parse(&html), deeper, depth + 1).await?;
            let title = [
                doc_title,
                inner.title.clone(),
                inner.heading.clone().unwrap_or_default(),
            ]
            .into_iter()
            .find(|one| !one.is_empty());
            let mut entry = Map::new();
            entry.insert("doc".to_owned(), json!(doc));
            if let Some(title) = &title {
                entry.insert("title".to_owned(), json!(title));
            }
            if !inner.blocks.iter().any(is_footage) {
                entry.insert(
                    "why".to_owned(),
                    json!("it has no footage ranges, so it isn't a script to reuse"),
                );
                skipped.insert(0, Value::Object(entry));
                continue;
            }
            let mut blocks = inner.blocks;
            for block in &mut blocks {
                if !notes_of(block)
                    .iter()
                    .any(|note| note.starts_with(REUSED_SCRIPT_NOTE))
                {
                    notes_mut(block).push(format!(
                        "{REUSED_SCRIPT_NOTE}https://docs.google.com/document/d/{doc}/edit"
                    ));
                }
                if let ScriptBlock::Footage { words, cut, .. } = block {
                    *words = None;
                    *cut = None;
                }
            }
            entry.insert(
                "footage".to_owned(),
                json!(blocks.iter().filter(|block| is_footage(block)).count()),
            );
            let at = after.min(parsed.blocks.len());
            parsed.blocks.splice(at..at, blocks);
            let mut front = vec![Value::Object(entry)];
            front.extend(inner.reused);
            reused.splice(0..0, front);
            skipped.splice(0..0, inner.skipped);
        }
        parsed.reused = reused;
        parsed.skipped = skipped;
        Ok(parsed)
    })
}

// ---------------------------------------------------------------------------
// Compilations (compilation_input.ts).

/// A compilation's pasted source.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub url: String,
    /// "script", "video", "folder" or "trello".
    pub kind: &'static str,
    pub reuse: bool,
    pub case: String,
    pub earlier: Option<String>,
    pub label: Option<String>,
}

fn cleaned(url: &str) -> String {
    url.trim_end_matches([')', ']', '}', ',', '.', ';'])
        .to_owned()
}

/// What a pasted link is, else `None`.
pub fn source_kind(value: &str) -> Option<&'static str> {
    let url = parsed_url(value)?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return None;
    }
    let host = url.host_str()?.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host == "docs.google.com" && doc_id(value).is_some() {
        return Some("script");
    }
    if host == "drive.google.com" && crate::drive_import::folder_id(value).is_some() {
        return Some("folder");
    }
    if [
        "drive.google.com",
        "drive.usercontent.google.com",
        "youtube.com",
        "youtu.be",
    ]
    .contains(&host)
        && footage_file(value).is_some()
    {
        return Some("video");
    }
    if review_code(value).is_some() {
        return Some("video");
    }
    if host == "trello.com" && is(&TRELLO_PATH, url.path()) {
        return Some("trello");
    }
    None
}

/// Puts a line break before each "case N:" or "reuse: <link>" run on after other words.
fn split_cases(text: &str) -> String {
    let Some(spaces) = Regex::new(r"[\t ]+").ok() else {
        return text.to_owned();
    };
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for run in spaces.find_iter(text) {
        let before = text.get(..run.start()).and_then(|head| head.chars().last());
        let ahead = text.get(run.end()..).unwrap_or("");
        if before.is_some_and(|char| !char.is_whitespace()) && is(&CASE_AHEAD, ahead) {
            out.push_str(text.get(at..run.start()).unwrap_or(""));
            out.push('\n');
            at = run.end();
        }
    }
    out.push_str(text.get(at..).unwrap_or(""));
    out
}

/// Markdown links, plain links and labelled case lists, read alike.
pub fn source_lines(text: &str) -> Vec<Source> {
    let mut out: Vec<Source> = Vec::new();
    let mut section = false;
    let mut marked = false;
    let mut current_case = String::new();
    let split = split_cases(text);
    let lines: Vec<&str> = split
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut active = !lines.iter().any(|line| is(&CASE_HEADING, line));
    for (index, line) in lines.iter().enumerate() {
        let heading = group(&CASE_HEADING, line);
        if let Some(number) = &heading {
            current_case.clone_from(number);
            section = false;
            marked = false;
            active = true;
        }
        let words = replace(&SOURCE_URL, line, " ");
        let reuse = is(&SAYS_REUSE, &words);
        if heading.is_none()
            && !current_case.is_empty()
            && is(&OTHER_FIELD, &words)
            && out.iter().any(|one| one.case == current_case)
        {
            active = false;
        }
        if !active {
            continue;
        }
        if heading.is_some() && reuse {
            section = true;
        }
        let urls: Vec<String> = SOURCE_URL
            .as_ref()
            .map(|re| {
                re.find_iter(line)
                    .map(|found| cleaned(found.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        if urls.is_empty() {
            if reuse {
                marked = true;
                section = line.trim().ends_with(':');
            } else if is(&SECTION_LINE, line) {
                section = false;
                marked = false;
            }
            continue;
        }
        for url in urls {
            let Some(kind) = source_kind(&url) else {
                continue;
            };
            let name = if current_case.is_empty() {
                format!("line-{index}")
            } else {
                current_case.clone()
            };
            if let Some(previous) = out.last_mut() {
                if (kind == "script" || kind == "trello")
                    && previous.kind == "video"
                    && previous.reuse
                    && previous.case == name
                {
                    previous.earlier = Some(url);
                    continue;
                }
            }
            if out.iter().any(|one| one.url == url && one.case == name) {
                continue;
            }
            let label = line
                .find(&url)
                .and_then(|at| line.get(..at))
                .and_then(|before| group(&MARKDOWN_LABEL, before))
                .map(|label| label.trim().to_owned())
                .filter(|label| !label.is_empty());
            let reuse =
                kind == "script" || reuse || marked || section || review_code(&url).is_some();
            out.push(Source {
                url,
                kind,
                reuse,
                case: name,
                earlier: None,
                label,
            });
        }
        marked = false;
    }
    out
}

fn strings_of(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .flat_map(|item| match item {
            Value::String(text) => vec![text.clone()],
            Value::Object(one) => {
                let mut out: Vec<String> = ["name", "url", "text"]
                    .iter()
                    .filter_map(|key| one.get(*key).and_then(Value::as_str).map(str::to_owned))
                    .collect();
                if let Some(Value::Array(more)) = one.get("checkItems") {
                    out.extend(strings_of(more));
                }
                out
            }
            _ => Vec::new(),
        })
        .collect()
}

fn array_of<'a>(card: &'a Value, key: &str) -> &'a [Value] {
    card.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn numbered(case: &str) -> bool {
    !case.is_empty() && case.bytes().all(|byte| byte.is_ascii_digit())
}

fn case_number(case: &str) -> u64 {
    case.parse().unwrap_or(0)
}

/// A Trello card's sources: its description's, then its attachments', checklists' and comments' (not thumbnails).
pub fn card_sources(card: &Value) -> Vec<Source> {
    let description = source_lines(card.get("desc").and_then(Value::as_str).unwrap_or(""));
    let labels = array_of(card, "attachmentLabels");
    let excluded: HashSet<String> = labels
        .iter()
        .filter_map(Value::as_str)
        .filter(|label| is(&REFERENCE_LABEL, label))
        .flat_map(source_lines)
        .map(|source| source.url)
        .collect();
    let labeled: Vec<String> = labels
        .iter()
        .chain(array_of(card, "attachments"))
        .flat_map(|item| match item {
            Value::String(text) if is(&REFERENCE_LABEL, text) || excluded.contains(text) => {
                Vec::new()
            }
            Value::Object(one) => {
                let name = one.get("name").and_then(Value::as_str).unwrap_or("");
                if is(&REFERENCE_NAME, name) {
                    Vec::new()
                } else {
                    vec![format!(
                        "{name} {}",
                        one.get("url").and_then(Value::as_str).unwrap_or("")
                    )]
                }
            }
            other => strings_of(std::slice::from_ref(other)),
        })
        .collect();
    let mut rest: Vec<Value> = array_of(card, "checklists").to_vec();
    rest.extend(array_of(card, "comments").iter().cloned());
    let mut extra_lines = labeled;
    extra_lines.extend(strings_of(&rest));
    let mut out = description;
    for item in extra_lines.iter().flat_map(|line| source_lines(line)) {
        let is_numbered = numbered(&item.case);
        if let Some(duplicate) = out
            .iter_mut()
            .find(|one| one.url == item.url && (!is_numbered || one.case == item.case))
        {
            duplicate.reuse = duplicate.reuse || item.reuse;
            continue;
        }
        let before = if is_numbered {
            out.iter().position(|one| {
                numbered(&one.case) && case_number(&one.case) > case_number(&item.case)
            })
        } else {
            None
        };
        match before {
            Some(at) => out.insert(at, item),
            None => out.push(item),
        }
    }
    out
}

/// A Trello card through the relay.
async fn read_card(app: &App, url: &str) -> Result<Value, String> {
    let id = parsed_url(url)
        .and_then(|parsed| parsed.path().split('/').nth(2).map(str::to_owned))
        .unwrap_or_default();
    super::trello::trello(
        app,
        Method::GET,
        &format!("/v1/trello/card?card={}", super::encode(&id)),
        None,
    )
    .await
    .map_err(|(status, value)| super::trello::refusal(status, &value))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// script mode's whole Doc text, each link as `label <URL>`, read as the Doc would be.
pub fn parse_script_text(text: &str, title: &str) -> Parsed {
    let Some(linked) = Regex::new(r"<\s*(https?://[^\s<>]+)\s*>").ok() else {
        return Parsed::default();
    };
    let paragraphs: Vec<String> = text
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut at = 0;
            let mut html = String::new();
            for found in linked.captures_iter(line) {
                let (Some(whole), Some(url)) = (found.get(0), found.get(1)) else {
                    continue;
                };
                html.push_str(&format!(
                    "<a href=\"{}\">{}</a>",
                    escape(url.as_str()),
                    escape(line.get(at..whole.start()).unwrap_or(""))
                ));
                at = whole.end();
            }
            format!("<p>{html}{}</p>", escape(line.get(at..).unwrap_or("")))
        })
        .collect();
    parse(&format!(
        "<html><head><title>{}</title></head><body>{}</body></html>",
        escape(title),
        paragraphs.join("\n")
    ))
}

/// Marks a reused script's blocks as kept as written (`url`: its script).
pub fn mark_reused_script(parsed: &mut Parsed, url: &str) {
    for block in &mut parsed.blocks {
        notes_mut(block).push(format!("{REUSED_SCRIPT_NOTE}{url}"));
        if let ScriptBlock::Footage { words, cut, .. } = block {
            *words = None;
            *cut = None;
        }
    }
}

/// A finished video by its review link: its project's approved (else newest) version with a full-quality file.
async fn look_up(app: &App, url: &str) -> Result<(String, String, u64), String> {
    let code = review_code(url).ok_or("That isn't a review link (feedback.spheceo.com/r/…).")?;
    let rows = app
        .cloud
        .query("reviews:open", &json!({}))
        .await
        .map_err(|failure| failure.message())?;
    let row = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|one| {
            one.get("url")
                .and_then(Value::as_str)
                .and_then(review_code)
                .is_some_and(|found| found == code)
        })
        .cloned();
    let Some((row, source)) = row.and_then(|row| {
        let source = row.get("sourceId").and_then(Value::as_str)?.to_owned();
        Some((row, source))
    }) else {
        return Err("That review link isn't one of Edit's videos: only a video shared for review from Edit can be put in whole.".to_owned());
    };
    let review = app
        .cloud
        .query("reviews:get", &json!({"sourceId": source}))
        .await
        .map_err(|failure| failure.message())?;
    let versions: Vec<&Value> = review
        .get("versions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|one| {
            one.get("deleted") != Some(&json!(true))
                && one.pointer("/meta/fullKey").is_some_and(Value::is_string)
        })
        .collect();
    let approved = row.pointer("/approved/version").and_then(Value::as_u64);
    let n_of = |one: &Value| one.get("n").and_then(Value::as_u64).unwrap_or(0);
    let chosen = versions
        .iter()
        .find(|one| approved.is_some_and(|approved| n_of(one) == approved))
        .or_else(|| versions.iter().max_by_key(|one| n_of(one)));
    let title = row.get("title").and_then(Value::as_str);
    let Some(chosen) = chosen else {
        return Err(format!(
            "“{}” has no full-quality file to put in: share it for review again from its project in Edit.",
            title.unwrap_or("That video")
        ));
    };
    let n = n_of(chosen);
    Ok((
        format!("review:{source}/{n}"),
        title.unwrap_or("Finished video").to_owned(),
        n,
    ))
}

/// Finished videos named by their review link, looked up before anything is saved.
async fn look_up_finished(app: &App, blocks: &mut [ScriptBlock]) -> Result<(), String> {
    let mut found: HashMap<String, (String, String, u64)> = HashMap::new();
    for block in blocks.iter_mut() {
        let ScriptBlock::Footage {
            url,
            file,
            start,
            end,
            label,
            notes,
            ..
        } = block
        else {
            continue;
        };
        if !file.starts_with(FINISHED_LINK) {
            continue;
        }
        let video = match found.get(url.as_str()) {
            Some(video) => video.clone(),
            None => {
                let video = look_up(app, url).await?;
                found.insert(url.clone(), video.clone());
                video
            }
        };
        file.clone_from(&video.0);
        if reuse_case_of(label).is_none() {
            *label = REUSE.to_owned();
        }
        *start = 0.0;
        *end = 1.0;
        notes.push(format!(
            "Finished video: {} (v{}), played as it is",
            video.1, video.2
        ));
    }
    Ok(())
}

/// A script pasted rather than linked: a Doc's words copied with their links, read as the Doc itself; `None` when
/// the text isn't a script.
pub fn pasted_script(text: &str) -> Option<Parsed> {
    let marked: Vec<String> = text
        .split('\n')
        .map(|line| {
            replace(&COMMENT_MARKER, line.strip_suffix('\r').unwrap_or(line), "")
                .trim()
                .to_owned()
        })
        .filter(|line| !line.is_empty())
        .collect();
    let unescape = |line: &str| replace(&MARKDOWN_ESCAPE, line, "$1").trim().to_owned();
    let lines: Vec<String> = marked.iter().map(|line| unescape(line)).collect();
    let posted = |line: &str| {
        bare_links(line)
            .iter()
            .any(|(_, _, url)| post_file(url).is_some())
    };
    let prose_lines = lines
        .iter()
        .filter(|line| {
            !line.contains("http://")
                && !line.contains("https://")
                && line.split_whitespace().count() >= 12
        })
        .count();
    if lines.len() < 3
        || prose_lines < 1
        || !lines
            .iter()
            .any(|line| is(&MARKDOWN_LINK, line) || posted(line))
    {
        return None;
    }
    let bare_html = |text: &str| {
        let mut out = String::new();
        let mut at = 0;
        for (start, end, url) in bare_links(text) {
            if footage_file(&url).is_none() {
                continue;
            }
            out.push_str(&escape(text.get(at..start).unwrap_or("")));
            out.push_str(&format!(
                "<a href=\"{}\">{}</a>",
                escape(&url),
                escape(&url)
            ));
            at = end;
        }
        out.push_str(&escape(text.get(at..).unwrap_or("")));
        out
    };
    let mut body = String::new();
    for whole in &marked {
        let bold = all_bold(whole);
        let line = unescape(bold.as_deref().unwrap_or(whole));
        let mut out = String::new();
        let mut at = 0;
        if let Some(re) = MARKDOWN_LINK.as_ref() {
            for found in re.captures_iter(&line) {
                let (Some(all), Some(label), Some(url)) =
                    (found.get(0), found.get(1), found.get(2))
                else {
                    continue;
                };
                out.push_str(&bare_html(line.get(at..all.start()).unwrap_or("")));
                out.push_str(&format!(
                    "<a href=\"{}\">{}</a>",
                    escape(url.as_str()),
                    escape(label.as_str())
                ));
                at = all.end();
            }
        }
        out.push_str(&bare_html(line.get(at..).unwrap_or("")));
        if bold.is_some() {
            body.push_str(&format!(
                "<p><span style=\"font-weight:700\">{out}</span></p>"
            ));
        } else {
            body.push_str(&format!("<p>{out}</p>"));
        }
    }
    let parsed = parse(&format!("<html><body>{body}</body></html>"));
    parsed.blocks.iter().any(is_footage).then_some(parsed)
}

/// A line all in bold: one `**…**` pair wrapping the whole line, none inside it.
fn all_bold(line: &str) -> Option<String> {
    let chars = chars_of(line);
    if chars.len() < 5
        || chars.get(..2) != Some(&['*', '*'])
        || chars.get(chars.len() - 2..) != Some(&['*', '*'])
    {
        return None;
    }
    let inner_end = chars.len() - 2;
    let pair_inside =
        (2..inner_end).any(|at| chars.get(at) == Some(&'*') && chars.get(at + 1) == Some(&'*'));
    (!pair_inside).then(|| cut(&chars, 2, inner_end))
}

/// Bare links not inside a Markdown link's `(…)` or `[…]`: (byte start, byte end, link).
fn bare_links(text: &str) -> Vec<(usize, usize, String)> {
    BARE_URL
        .as_ref()
        .map(|re| {
            re.find_iter(text)
                .filter(|found| {
                    let before = text
                        .get(..found.start())
                        .and_then(|head| head.chars().last());
                    before != Some('(') && before != Some('[')
                })
                .map(|found| (found.start(), found.end(), found.as_str().to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

/// Letters and digits only, to compare a card's name with a script's heading or title.
fn plain_name(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|char| char.is_alphanumeric())
        .collect()
}

/// A YouTube video's title from its public oEmbed; `None` when YouTube doesn't say in a few seconds.
async fn youtube_title(app: &App, url: &str) -> Option<String> {
    if !footage_file(url)?.starts_with("youtube:") {
        return None;
    }
    let answer = app
        .relay
        .http()
        .get(format!(
            "https://www.youtube.com/oembed?format=json&url={}",
            super::encode(url)
        ))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !answer.status().is_success() {
        return None;
    }
    let value: Value = serde_json::from_slice(&answer.bytes().await.ok()?).ok()?;
    let title = value.get("title")?.as_str()?.trim().to_owned();
    (!title.is_empty()).then_some(title)
}

/// A Trello card whose own script is attached (a Doc headed like the card, or one using most of its case videos):
/// that Doc is the edit, its reused cases with it; `None` when the card has no script of its own.
async fn with_card_script(
    app: &App,
    card: &Value,
    found: &[Source],
) -> Result<Option<(Parsed, Value)>, String> {
    let cases: Vec<&Source> = found
        .iter()
        .filter(|source| numbered(&source.case) && source.kind == "video")
        .collect();
    let name = plain_name(card.get("name").and_then(Value::as_str).unwrap_or(""));
    let mut seen: HashSet<String> = HashSet::new();
    for candidate in found {
        if candidate.kind != "script" || numbered(&candidate.case) {
            continue;
        }
        let Some(id) = doc_id(&candidate.url) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let (html, doc_title) = fetch_doc(app, &id).await?;
        let mut parsed = parse(&html);
        if parsed.title.is_empty() {
            parsed.title.clone_from(&doc_title);
        }
        let mut parsed = join_cases(app, parsed, HashSet::from([id.clone()]), 0).await?;
        let mut files: HashSet<String> = parsed
            .blocks
            .iter()
            .filter_map(|block| match block {
                ScriptBlock::Footage { file, .. } => Some(file.clone()),
                ScriptBlock::Narration { .. } => None,
            })
            .collect();
        if files.is_empty() {
            continue;
        }
        let used = cases
            .iter()
            .filter(|source| files.contains(&footage_file(&source.url).unwrap_or_default()))
            .count();
        let titled = name.chars().count() >= 12
            && [
                parsed.heading.clone().unwrap_or_default(),
                parsed.title.clone(),
                doc_title.clone(),
            ]
            .iter()
            .any(|one| plain_name(one).contains(&name));
        if !titled && !(!cases.is_empty() && used * 2 >= cases.len()) {
            continue;
        }
        let first_of = |blocks: &[ScriptBlock], wanted: &str| {
            blocks.iter().position(
                |block| matches!(block, ScriptBlock::Footage { file, .. } if file == wanted),
            )
        };
        for source in &cases {
            let Some(file) = footage_file(&source.url) else {
                continue;
            };
            if files.contains(&file) {
                continue;
            }
            let label = match source
                .label
                .as_ref()
                .filter(|label| !label.starts_with("http://") && !label.starts_with("https://"))
            {
                Some(label) => Some(label.clone()),
                None => youtube_title(app, &source.url).await,
            };
            let named = label.map_or_else(
                || format!("Case {}", source.case),
                |label| format!("Case {}: {label}", source.case),
            );
            if !source.reuse {
                parsed.skipped.push(json!({"doc": source.url, "title": named, "why": "the card's script doesn't use it"}));
                continue;
            }
            let at = cases
                .iter()
                .filter(|other| case_number(&other.case) > case_number(&source.case))
                .filter_map(|other| {
                    first_of(
                        &parsed.blocks,
                        &footage_file(&other.url).unwrap_or_default(),
                    )
                })
                .min()
                .unwrap_or(parsed.blocks.len());
            let mut notes = vec![format!("Case {}: {}", source.case, source.url)];
            if let Some(label) = &source.label {
                notes.push(format!("Source: {label}"));
            }
            parsed
                .blocks
                .insert(at, footage(&source.url, &file, 0.0, 1.0, REUSE, notes));
            files.insert(file);
        }
        for other in found {
            let doc = if other.kind == "script" {
                doc_id(&other.url)
            } else {
                None
            };
            if let Some(doc) = doc {
                if doc != id && !numbered(&other.case) && seen.insert(doc) {
                    parsed.skipped.push(json!({"doc": other.url, "why": "an attached Doc besides the card's script"}));
                }
            }
        }
        let covered = cases
            .iter()
            .filter(|source| files.contains(&footage_file(&source.url).unwrap_or_default()))
            .count();
        let title = if parsed.title.is_empty() {
            doc_title
        } else {
            parsed.title.clone()
        };
        let summary =
            json!({"title": title, "covered": covered, "cases": cases.len(), "url": candidate.url});
        return Ok(Some((parsed, summary)));
    }
    Ok(None)
}

/// Resolves every source before anything is saved: a failure never makes a partial script.
pub async fn read(app: &App, input: &str) -> Result<Parsed, String> {
    if let Some(pasted) = pasted_script(input) {
        return Ok(pasted);
    }
    let mut sources = source_lines(input);
    if sources.is_empty() {
        return Err("Paste Google Docs scripts, Google Drive folders or files, YouTube videos, or a Trello card.".to_owned());
    }
    if sources.len() > MOST_SOURCES {
        return Err("Import at most 40 cases at a time.".to_owned());
    }
    let ordinary_doc = sources.len() == 1
        && sources
            .first()
            .is_some_and(|source| source.kind == "script")
        && !is(&REUSE_ANYWHERE, input);
    let mut blocks: Vec<ScriptBlock> = Vec::new();
    let mut reused: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut title = String::new();
    let mut style: Option<&'static str> = None;
    let mut card_script: Option<Value> = None;
    // Every source once from the start: what came before a card stays unique as the card's own are spliced in, so
    // only links after the one being read are ever left out.
    let (unique, mut dropped) = unique_sources(sources);
    sources = unique;
    let mut at = 0;
    while let Some(source) = sources.get(at).cloned() {
        if source.kind == "trello" {
            let card = read_card(app, &source.url).await?;
            if title.is_empty() {
                title = card
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
            }
            let found: Vec<Source> = card_sources(&card)
                .into_iter()
                .filter(|one| one.kind != "trello")
                .collect();
            if found.is_empty() {
                return Err("That Trello card has no supported case links.".to_owned());
            }
            if let Some((parsed, summary)) = with_card_script(app, &card, &found).await? {
                if !parsed.title.is_empty() {
                    title = parsed.title;
                }
                style = style.or(parsed.style);
                blocks.extend(parsed.blocks);
                reused.extend(parsed.reused);
                skipped.extend(parsed.skipped);
                card_script = Some(summary);
                at += 1;
                continue;
            }
            sources.splice(at..=at, found);
            // A link pasted beside the card that the card holds already (or one the card lists twice) is one source,
            // kept where it's first (#201: a card's Drive folder pasted again with `?usp=sharing` came in twice).
            let (kept, left) = unique_sources(std::mem::take(&mut sources));
            sources = kept;
            dropped.extend(left);
            if sources.len() > MOST_SOURCES {
                return Err("Import at most 40 cases at a time.".to_owned());
            }
            continue;
        }
        if source.kind == "script" {
            let id = doc_id(&source.url).unwrap_or_default();
            let (html, name) = fetch_doc(app, &id).await?;
            let mut parsed = parse(&html);
            if parsed.title.is_empty() {
                parsed.title = name;
            }
            let mut parsed = join_cases(app, parsed, HashSet::from([id]), 0).await?;
            if !parsed.blocks.iter().any(is_footage) {
                let named = if parsed.title.is_empty() {
                    &source.url
                } else {
                    &parsed.title
                };
                return Err(format!("The script {named} has no linked footage ranges."));
            }
            if !ordinary_doc {
                mark_reused_script(&mut parsed, &source.url);
            }
            if title.is_empty() {
                title.clone_from(&parsed.title);
            }
            style = style.or(parsed.style);
            blocks.extend(parsed.blocks);
            reused.extend(parsed.reused);
            skipped.extend(parsed.skipped);
            at += 1;
            continue;
        }
        let files: Vec<(String, String)> = if source.kind == "folder" {
            let folder = crate::drive_import::folder_id(&source.url).unwrap_or_default();
            crate::drive_import::recordings_in(app, &folder)
                .await?
                .into_iter()
                .map(|file| {
                    (
                        format!("https://drive.google.com/file/d/{}/view", file.id),
                        file.name,
                    )
                })
                .collect()
        } else {
            vec![(source.url.clone(), String::new())]
        };
        if files.is_empty() {
            return Err("There's no video in that Drive folder.".to_owned());
        }
        if source.reuse && files.len() > 1 {
            return Err("For a finished reused video, paste its file link rather than a folder of recordings.".to_owned());
        }
        for (url, name) in files {
            let mut notes = vec![format!("Case {}: {}", source.case, source.url)];
            if let Some(earlier) = &source.earlier {
                notes.push(format!("Earlier script: {earlier}"));
            }
            if !name.is_empty() {
                notes.push(format!("Source: {name}"));
            }
            let file = footage_file(&url).unwrap_or_default();
            let label = if source.reuse { REUSE } else { WHOLE_SOURCE };
            blocks.push(footage(&url, &file, 0.0, 1.0, label, notes));
        }
        at += 1;
    }
    look_up_finished(app, &mut blocks).await?;
    if !dropped.is_empty() {
        crate::diag::info(
            "script",
            &format!(
                "the same source pasted twice, read once: {}",
                dropped
                    .iter()
                    .map(|one| one.url.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    if title.is_empty() {
        title = if sources.len() > 1 {
            "Compilation"
        } else {
            "Imported footage"
        }
        .to_owned();
    }
    Ok(Parsed {
        title,
        blocks,
        reused,
        skipped,
        style,
        card_script,
        dropped: dropped.iter().map(super::sources::Dropped::json).collect(),
        ..Parsed::default()
    })
}

/// Sources with each kept once, by what it is however its link is written (`sources::same_source`): a reused case
/// and new footage of one video stay apart. The first of each is kept; the rest are said.
fn unique_sources(given: Vec<Source>) -> (Vec<Source>, Vec<super::sources::Dropped>) {
    let mut kept: Vec<Source> = Vec::with_capacity(given.len());
    let mut dropped = Vec::new();
    for source in given {
        let first = kept.iter().find(|one| {
            one.reuse == source.reuse
                && one.kind != "trello"
                && super::sources::same_source(&one.url, &source.url)
        });
        match first {
            Some(first) => dropped.push(super::sources::Dropped {
                url: source.url.clone(),
                kept: first.url.clone(),
            }),
            None => kept.push(source),
        }
    }
    (kept, dropped)
}

/// How much a script holds, for the import dialog's preview.
pub fn summary(parsed: &Parsed) -> Value {
    let mut files: Vec<&str> = Vec::new();
    let (mut footage_count, mut narration, mut whole) = (0_u64, 0_u64, 0_u64);
    let mut seconds = 0.0;
    let mut finished: Vec<String> = Vec::new();
    for block in &parsed.blocks {
        for note in notes_of(block) {
            if let Some(name) = note.strip_prefix("Finished video: ") {
                let name = name
                    .strip_suffix(", played as it is")
                    .unwrap_or(name)
                    .to_owned();
                if !finished.contains(&name) {
                    finished.push(name);
                }
            }
        }
        match block {
            ScriptBlock::Footage {
                file,
                start,
                end,
                label,
                ..
            } => {
                footage_count += 1;
                if reused_label(label) || label == WHOLE_SOURCE {
                    whole += 1;
                } else {
                    seconds += end - start;
                }
                if !files.contains(&file.as_str()) {
                    files.push(file);
                }
            }
            ScriptBlock::Narration { .. } => {
                narration += 1;
                seconds += CUT_IN_SECONDS;
            }
        }
    }
    let mut out = json!({
        "files": files.len(),
        "footage": footage_count,
        "narration": narration,
        "seconds": number(seconds),
        "title": parsed.title,
    });
    let fields = super::store::object(&mut out);
    if whole > 0 {
        fields.insert("whole".to_owned(), json!(whole));
    }
    if !parsed.reused.is_empty() {
        fields.insert("reused".to_owned(), json!(parsed.reused));
    }
    if !parsed.skipped.is_empty() {
        fields.insert("skipped".to_owned(), json!(parsed.skipped));
    }
    if let Some(style) = parsed.style {
        fields.insert("style".to_owned(), json!(style));
    }
    if !finished.is_empty() {
        fields.insert("finished".to_owned(), json!(finished));
    }
    if let Some(card) = &parsed.card_script {
        fields.insert("cardScript".to_owned(), card.clone());
    }
    if !parsed.dropped.is_empty() {
        fields.insert("duplicatesDropped".to_owned(), json!(parsed.dropped));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_lines_in_docs_are_kept_with_the_first_cut_in() {
        let narration = "The detective walked into the room and sat beside the door.";
        let file = "1RecordingAbCdEfGh";
        let url = format!("https://drive.google.com/file/d/{file}/view");
        for line in [
            format!(r#"<p>Voice-over: <a href="{url}">Audio</a></p>"#),
            format!(r#"<p>VO - <a href="{url}">Audio</a></p>"#),
            format!(r#"<p>Recording: {url}</p>"#),
            format!(r#"<p>Narration recording — <a href="{url}">Audio</a></p>"#),
        ] {
            for html in [
                format!("{line}<p>{narration}</p>"),
                format!("<p>{narration}</p>{line}"),
            ] {
                let parsed = parse(&html);
                assert!(
                    matches!(
                        parsed.blocks.as_slice(),
                        [ScriptBlock::Narration { text, notes, .. }]
                        if text == narration && notes == &[format!("{RECORDING_NOTE}{url}")]
                    ),
                    "{html}: {:?}",
                    parsed.blocks
                );
            }
        }
    }

    #[test]
    fn every_pattern_compiles() {
        for pattern in [
            &RECORDING_LINE,
            &META_LINE,
            &SENTENCE_END,
            &REUSE_WORD,
            &CASE_COMMENT,
            &REUSE_NOTE,
            &DOC_LINK,
            &DOC_URL,
            &ANY_URL,
            &WORD,
            &LEADING_JOINS,
            &TRAILING_JOINS,
            &LABEL_END,
            &HEADER_WORD,
            &QUOTED,
            &BOLD_CLASS,
            &BOLD_STYLE,
            &PLAIN_START,
            &CLOCK_START,
            &REVIEW_HOST,
            &REVIEW_PATH,
            &TRELLO_PATH,
            &SOURCE_URL,
            &CASE_HEADING,
            &CASE_AHEAD,
            &SAYS_REUSE,
            &OTHER_FIELD,
            &SECTION_LINE,
            &MARKDOWN_LABEL,
            &REUSE_ANYWHERE,
            &REFERENCE_LABEL,
            &REFERENCE_NAME,
            &COMMENT_MARKER,
            &MARKDOWN_ESCAPE,
            &MARKDOWN_LINK,
            &BARE_URL,
        ] {
            assert!(pattern.is_some());
        }
    }

    #[test]
    fn a_link_pasted_beside_its_card_is_read_once() {
        let card = json!({"name": "Two cases", "desc": "Case 1: https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp?usp=sharing\nCase 2: https://www.youtube.com/watch?v=dQw4w9WgXcQ"});
        let mut found = card_sources(&card);
        found.push(Source {
            url: "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp".to_owned(),
            kind: "folder",
            reuse: false,
            case: "line-1".to_owned(),
            earlier: None,
            label: None,
        });
        found.push(Source {
            url: "https://youtu.be/dQw4w9WgXcQ".to_owned(),
            kind: "video",
            reuse: false,
            case: "line-2".to_owned(),
            earlier: None,
            label: None,
        });
        let (kept, dropped) = unique_sources(found);
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert_eq!(dropped.len(), 2);
        assert!(dropped
            .iter()
            .any(|one| one.url == "https://youtu.be/dQw4w9WgXcQ"));
    }

    #[test]
    fn ranges_and_timestamps() {
        let found = find_ranges("Open (01:31 - 01:37) then 1:02:03–1:02:09 and 5:61-6:00 or 12:00");
        assert_eq!(found.len(), 2);
        assert_eq!(
            found.first().map(|range| (range.from, range.to)),
            Some((91.0, 97.0))
        );
        assert_eq!(
            found.get(1).map(|range| (range.from, range.to)),
            Some((3723.0, 3729.0))
        );
    }

    #[test]
    fn a_doc_reads_into_footage_and_narration() {
        let html = r##"<html><head><title>INTERRO Jane Doe</title><style>.c1{font-weight:700}</style></head><body>
<p><span>INTERRO Jane Doe - The Interview</span></p>
<p><span>In March a woman walked into the station and asked to speak with a detective about her neighbour.</span></p>
<p><a href="https://www.google.com/url?q=https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view&amp;sa=D">(00:10 - 00:20)</a><a href="#cmnt1" id="cmnt_ref1">[a]</a></p>
<p><span>She sat down and the questions began right away.</span></p>
<p>(00:30 - 00:42)</p>
<div><p><a href="#cmnt_ref1" id="cmnt1">[a]</a>so I....went home</p></div>
</body></html>"##;
        let parsed = parse(html);
        assert_eq!(parsed.title, "INTERRO Jane Doe");
        assert_eq!(parsed.style, Some("interrogation"));
        assert_eq!(parsed.blocks.len(), 4);
        match parsed.blocks.get(1) {
            Some(ScriptBlock::Footage {
                file,
                start,
                end,
                words,
                label,
                ..
            }) => {
                assert_eq!(file, "1AbCdEfGhIjKlMnOp");
                assert_eq!((*start, *end), (10.0, 20.0));
                assert_eq!(label, "00:10 - 00:20");
                // The comment's cue, from its first word to its last (cueWords).
                assert_eq!(words, &Some(["so".to_owned(), "home".to_owned()]));
            }
            other => panic!("not footage: {other:?}"),
        }
        match parsed.blocks.get(3) {
            Some(ScriptBlock::Footage { file, start, .. }) => {
                assert_eq!(file, "1AbCdEfGhIjKlMnOp");
                assert_eq!(*start, 30.0);
            }
            other => panic!("not footage: {other:?}"),
        }
        let summary = summary(&parsed);
        assert_eq!(summary.get("files"), Some(&json!(1)));
        assert_eq!(summary.get("seconds"), Some(&json!(28)));
        assert_eq!(summary.get("narration"), Some(&json!(2)));
    }

    #[test]
    fn compilation_lines() {
        let sources = source_lines(
            "Case 1: https://www.youtube.com/watch?v=abcdefghijk\nCase 2 reuse: https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view",
        );
        assert_eq!(sources.len(), 2);
        assert_eq!(
            sources
                .first()
                .map(|one| (one.kind, one.reuse, one.case.as_str())),
            Some(("video", false, "1"))
        );
        assert_eq!(
            sources
                .get(1)
                .map(|one| (one.kind, one.reuse, one.case.as_str())),
            Some(("video", true, "2"))
        );
    }

    #[test]
    fn links_name_their_files() {
        assert_eq!(
            footage_file("https://youtu.be/abcdefghijk?t=86"),
            Some("youtube:abcdefghijk".to_owned())
        );
        assert_eq!(
            link_start("https://youtu.be/abcdefghijk?t=1m26s"),
            Some(86.0)
        );
        let post =
            post_file("https://www.instagram.com/reel/DU6q9WeEjRX/?igsh=x").unwrap_or_default();
        assert_eq!(
            post_url(&post),
            Some("https://www.instagram.com/reel/DU6q9WeEjRX/".to_owned())
        );
        assert_eq!(
            review_code("https://feedback.spheceo.com/r/abcdefghijklmnop"),
            Some("abcdefghijklmnop".to_owned())
        );
        assert_eq!(
            decode_entities("a&nbsp;b &amp; &#8217;c&zz;"),
            "a b & ’c&zz;"
        );
    }
}
