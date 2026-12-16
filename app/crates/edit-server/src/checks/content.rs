//! What a graphic says about the real people in this video, and whether it's this video's graphic at all
//! (content_audit.ts). Text clips are read as text, a coded effect as the strings its page shows or sets:
//! - `charge_victim_verdict`: "Guilty: <the victim>", which accuses the wrong person.
//! - `graphic_foreign_names`: people or places this video's cast, script, research and footage never name. A name set or
//!   labelled as a person or place ("victim = …", "Location: …") is enough by itself; a free capitalised phrase counts
//!   only when the channel's other edits name exactly that, so "Life Without Parole" never does.
//! - `effect_small_text`: type under 20 px at 1080p in a graphic's code.
//!
//! The other edits' names are read in the background, kept a quarter of an hour by channel; until then none is known
//! and nothing waits.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use edit_core::{Clip, ClipContent, Project, ScriptBlock};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Value};

use super::speech::Heard;
use super::view::{is_text, is_video, name, one, pattern, View};
use crate::App;

/// The smallest type a phone can read, at 1080p.
const SMALLEST: f64 = 20.0;
/// How long the channel's other edits' names are kept.
const KEPT: Duration = Duration::from_secs(15 * 60);

/// Every match of a pattern, made once.
macro_rules! finder {
    ($name:ident, $given:expr) => {
        static $name: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new($given).ok());
    };
}

finder!(
    COUNTS,
    r"\b(?:(?i:murdering|killing|manslaughter of|abuse of|assaulting|kidnapping))\s+([A-Z][\p{L}'’.-]*(?:\s+[A-Z][\p{L}'’.-]*){0,3})"
);
finder!(
    ROLE_KEY,
    r#"(?i)\b(?:person|victim|victims|suspect|accused|defendant|offender|officer|detective|witness|location|place|city|county|state)\s*[:=]\s*(?:"([^"'`]{2,90})"|'([^"'`]{2,90})'|`([^"'`]{2,90})`)"#
);
finder!(
    LABELLED,
    r#"(?i)\b(?:victim|accused|suspect|defendant|offender|location)\s*:\s*([^\n"'<>{}\[\],;]{2,90})"#
);
finder!(
    PROPER,
    r"\b[A-Z][\p{L}'’.-]+(?:[ \t]+(?:of|the|de|del|der|van|von|le|la)[ \t]+)?(?:[ \t]+[A-Z][\p{L}'’.-]+){1,3}\b"
);
finder!(
    LITERAL,
    r#""((?:\\.|[^"\\\n])*)"|'((?:\\.|[^'\\\n])*)'|`((?:\\.|[^`\\\n])*)`"#
);
finder!(MARKUP, r"(?s)`([^`]*<[A-Za-z][^`]*)`");
finder!(
    UNSEEN,
    r"(?is)<script\b[^>]*>.*?</script>|<style\b[^>]*>.*?</style>"
);
finder!(TAG, r"<[^>]*>");
finder!(
    SAID_OF,
    r"(?is)\s+(?:was|were|is|are|has|have|had|said|says|pleaded|convicted|guilty)\b.*$"
);
finder!(CSS_SIZE, r"(?i)font-size\s*:\s*(\d+(?:\.\d+)?)px");
finder!(SCRIPT_SIZE, r#"fontSize\s*[:=]\s*["'`]?(\d+(?:\.\d+)?)px"#);
finder!(
    FONT_SIZE,
    r#"(?i)\bfont\s*[:=]\s*["'`](?:[a-z]+\s+|\d{3}\s+)*(\d+(?:\.\d+)?)px"#
);

pattern!(
    VERDICT,
    r"(?i)\b(?:pleaded\s+guilty|pled\s+guilty|guilty|convicted)\b"
);
pattern!(OF_A_COUNT, r"(?i)\b(?:of|for|to)\b");
pattern!(PARTICLE, r"(?i)^(van|von|de|del|der|la|le)$");
pattern!(
    SPEECH_OR_DATE,
    r"(?i)^(Subtitle|Caption|Quote|Countdown|Date)\b"
);
// A string that names something in code rather than shows it: one lower-case word, a key, a path.
pattern!(NAMING, r"^[a-z0-9_$./#:@-]*$");
pattern!(
    FILE_NAME,
    r"(?i)^(https?:|/|\./|edit-fonts/|[\w-]+\.(?:js|css|png|jpe?g|webp|mp4|webm|woff2?|ttf|otf)$)"
);
pattern!(CAPITALISED, r"[A-Z][a-z]+");

const NOT_PEOPLE: [&str; 24] = [
    "file viewer",
    "photo inset",
    "internet janitor",
    "youtube video",
    "google earth",
    "google maps",
    "public records",
    "police department",
    "superior court",
    "district attorney",
    "county jail",
    "breaking news",
    "channel banner",
    "end screen",
    "next video",
    "watch more",
    "geist mono",
    "akwe pro",
    "reenie beanie",
    "open sans",
    "crime scene",
    "viewer discretion",
    "actual photo",
    "illustrative image",
];

/// What `regex` finds in `text`: its first group that matched, else the whole.
fn all<'t>(regex: &Option<Regex>, text: &'t str) -> Vec<&'t str> {
    let Some(regex) = regex else {
        return Vec::new();
    };
    regex
        .captures_iter(text)
        .filter_map(|found| {
            let group = (1..found.len()).find_map(|at| found.get(at));
            group.or_else(|| found.get(0)).map(|one| one.as_str())
        })
        .collect()
}

fn without(regex: &Option<Regex>, text: &str, by: &str) -> String {
    regex.as_ref().map_or_else(
        || text.to_owned(),
        |regex| regex.replace_all(text, by).into_owned(),
    )
}

fn spaced(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A Latin letter without its accent.
fn plain(letter: char) -> char {
    const LETTERS: [(&str, char); 11] = [
        ("àáâãäåāăą", 'a'),
        ("çćč", 'c'),
        ("ďđ", 'd'),
        ("èéêëēėęě", 'e'),
        ("ìíîïīį", 'i'),
        ("łĺľ", 'l'),
        ("ñńň", 'n'),
        ("òóôõöøōő", 'o'),
        ("śšş", 's'),
        ("ùúûüūůű", 'u'),
        ("ýÿžźż", 'y'),
    ];
    if letter.is_ascii() {
        return letter;
    }
    if matches!(letter, 'ž' | 'ź' | 'ż') {
        return 'z';
    }
    LETTERS
        .iter()
        .find(|(accented, _)| accented.contains(letter))
        .map_or(letter, |(_, plain)| *plain)
}

/// Words as compared: lower case, no accents, punctuation as spaces.
fn comparable(text: &str) -> String {
    let letters: String = text
        .to_lowercase()
        .chars()
        .map(|one| {
            if one.is_alphanumeric() {
                plain(one)
            } else {
                ' '
            }
        })
        .collect();
    spaced(&letters)
}

/// `what` word for word in `said` (both compared forms).
fn says(said: &str, what: &str) -> bool {
    !what.is_empty() && format!(" {said} ").contains(&format!(" {what} "))
}

/// A cast name without "(Mother)" or its label's colon.
fn clean_name(given: &str) -> String {
    let mut out = String::new();
    let mut inside = 0_i32;
    for one in given.chars() {
        match one {
            '(' => inside += 1,
            ')' if inside > 0 => {
                inside -= 1;
                out.push(' ');
            }
            _ if inside == 0 => out.push(one),
            _ => {}
        }
    }
    spaced(out.trim().trim_end_matches(':'))
}

/// The words an effect's code may show: its string literals that aren't names, and its page's text.
pub fn shown_words(code: &str) -> Vec<String> {
    let page = without(&TAG, &without(&UNSEEN, code, " "), "\n");
    all(&LITERAL, code)
        .into_iter()
        .filter(|literal| !NAMING.is(literal))
        .chain(page.lines())
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

/// The text an effect shows or declares: its settings for a person or place whole ("victim = "Name""), the strings its
/// code may show, and the text of markup built in a template.
pub fn strings_in_effect(code: &str) -> Vec<String> {
    let settings = ROLE_KEY
        .as_ref()
        .map(|regex| {
            regex
                .find_iter(code)
                .map(|found| found.as_str().to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let markup = all(&MARKUP, code).into_iter().flat_map(|markup| {
        let text = without(&TAG, &without(&UNSEEN, markup, " "), "\u{0}");
        text.split('\u{0}').map(str::to_owned).collect::<Vec<_>>()
    });
    let mut out: Vec<String> = Vec::new();
    for piece in settings.into_iter().chain(shown_words(code)).chain(markup) {
        let unescaped = piece
            .replace("\\n", "\n")
            .replace("\\\"", "\"")
            .replace("\\'", "'")
            .replace("\\`", "`")
            .replace("\\\\", "\\");
        let text = without(&TAG, &unescaped, " ")
            .lines()
            .map(spaced)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned();
        let length = text.chars().count();
        let shown = (2..=500).contains(&length)
            && text.chars().any(char::is_alphabetic)
            && !FILE_NAME.is(&text)
            && (text.contains(char::is_whitespace) || CAPITALISED.is(&text));
        if shown && !out.contains(&text) {
            out.push(text);
        }
    }
    out
}

/// A graphic's words: whose clip, and which effect's.
struct Shown<'a> {
    text: String,
    clip: &'a Clip,
    effect: Option<&'a str>,
}

impl Shown<'_> {
    fn issue(&self, kind: &str, more: Value) -> Value {
        let mut issue = json!({ "kind": kind, "clip": self.clip.id, "start": self.clip.start });
        if let Some(fields) = issue.as_object_mut() {
            if let Some(effect) = self.effect {
                fields.insert("effect".to_owned(), json!(effect));
            }
            if let Value::Object(more) = more {
                fields.extend(more);
            }
        }
        issue
    }
}

/// Each effect on the timeline, at the first clip that plays it.
fn effects<'a>(view: &View<'a>) -> Vec<(&'a str, &'a Clip)> {
    let mut out: Vec<(&str, &Clip)> = Vec::new();
    for clip in view.clips().filter(|clip| is_video(clip)) {
        let Some(effect) = view.media(clip).and_then(|media| media.effect.as_deref()) else {
            continue;
        };
        match out.iter_mut().find(|(known, _)| *known == effect) {
            Some(known) if clip.start < known.1.start => known.1 = clip,
            Some(_) => {}
            None => out.push((effect, clip)),
        }
    }
    out
}

/// Every graphic's words: text clips that aren't speech, a caption or a date, and each coded effect's strings.
fn graphics<'a>(view: &View<'a>, pages: &HashMap<String, String>) -> Vec<Shown<'a>> {
    let mut out: Vec<Shown> = view
        .clips()
        .filter(|clip| is_text(clip) && !view.on_subtitles(clip) && !SPEECH_OR_DATE.is(name(clip)))
        .filter_map(|clip| {
            let ClipContent::Text { text, .. } = &clip.content else {
                return None;
            };
            Some(Shown {
                text: text.clone(),
                clip,
                effect: None,
            })
        })
        .collect();
    for (effect, clip) in effects(view) {
        let text = pages
            .get(effect)
            .map(|page| strings_in_effect(page).join("\n"))
            .unwrap_or_default();
        if !text.is_empty() {
            out.push(Shown {
                text,
                clip,
                effect: Some(effect),
            });
        }
    }
    out
}

// --------------------------------------------------------------- the verdict

/// The victims as a graphic may name them: full, by part, and anyone worded as a count ("murdering Sherri Rasmussen").
/// Longest first.
fn victims(project: &Project, shown: &[Shown]) -> Vec<String> {
    let cast = project
        .people
        .iter()
        .filter(|person| person.role == "victim")
        .flat_map(|person| {
            [&person.name, &person.label]
                .into_iter()
                .chain(&person.names)
        })
        .cloned();
    let counted = shown
        .iter()
        .flat_map(|one| all(&COUNTS, &one.text))
        .map(str::to_owned);
    let mut out: Vec<String> = Vec::new();
    for given in cast.chain(counted) {
        let whole = clean_name(&given);
        if whole.chars().count() < 2 || !whole.chars().any(char::is_alphabetic) {
            continue;
        }
        let parts = whole
            .split(' ')
            .filter(|part| part.chars().count() > 2 && !PARTICLE.is(part));
        for one in std::iter::once(whole.as_str()).chain(parts) {
            if !out.iter().any(|known| known == one) {
                out.push(one.to_owned());
            }
        }
    }
    out.sort_by_key(|name| std::cmp::Reverse(name.chars().count()));
    out
}

/// `text` up to the first full stop that ends a sentence (after a word, not an initial).
fn sentence(text: &str) -> &str {
    let mut before = [' ', ' '];
    let mut letters = text.char_indices().peekable();
    while let Some((at, one)) = letters.next() {
        let ends = letters.peek().is_none_or(|(_, next)| next.is_whitespace());
        if matches!(one, '.' | '!' | '?')
            && ends
            && before
                .iter()
                .all(|one| one.is_lowercase() || one.is_numeric())
        {
            return text.get(..at).unwrap_or(text);
        }
        before = [before[1], one];
    }
    text
}

/// `victim` standing by itself in `text`: after a space, a colon or a dash, not "Doe's".
fn stands_alone(text: &str, victim: &str) -> bool {
    let (text, victim) = (text.to_lowercase(), victim.to_lowercase());
    text.match_indices(&victim).any(|(at, found)| {
        let before = text.get(..at).and_then(|before| before.chars().next_back());
        let after = text
            .get(at + found.len()..)
            .and_then(|after| after.chars().next());
        before.is_none_or(|one| one.is_whitespace() || matches!(one, ':' | '—' | '–' | '-'))
            && after
                .is_none_or(|one| one.is_whitespace() || matches!(one, '.' | ',' | ';' | '!' | '?'))
    })
}

fn verdicts(project: &Project, shown: &[Shown]) -> Vec<Value> {
    let victims = victims(project, shown);
    let accused = project
        .people
        .iter()
        .find(|person| matches!(person.role.as_str(), "suspect" | "defendant"));
    let mut issues = Vec::new();
    for item in shown {
        let lines: Vec<&str> = item
            .text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let wrong = lines.iter().enumerate().find_map(|(at, line)| {
            if !VERDICT.is(line) || OF_A_COUNT.is(line) {
                return None;
            }
            let near: Vec<&str> = lines.iter().skip(at).take(3).copied().collect();
            let near = near.join("\n");
            let victim = victims
                .iter()
                .find(|victim| stands_alone(sentence(&near), victim))?;
            Some((*line, victim))
        });
        let Some((line, victim)) = wrong else {
            continue;
        };
        let wording = accused.map_or_else(
            || "Convicted of murdering <victim>".to_owned(),
            |person| {
                format!(
                    "{} — convicted of murdering {victim}",
                    clean_name(&person.name)
                )
            },
        );
        issues.push(item.issue("charge_victim_verdict", json!({
            "victim": victim,
            "text": line,
            "fix": format!("word the charge as the accused's verdict and the victim as the count ({wording}); never \"Guilty: {victim}\" or \"Pleaded guilty: {victim}\", which says the victim is guilty"),
        })));
    }
    issues
}

// ------------------------------------------------------- another case's names

/// A name with its trailing punctuation and what's said of it ("… was convicted") off.
fn candidate(given: &str) -> Option<String> {
    let bare = given.replace("\\n", " ");
    let bare = bare.trim_end_matches([',', ';', ':', '.', '!', '?']);
    let name = spaced(&without(&SAID_OF, bare, ""));
    let key = comparable(&name);
    (name.chars().count() >= 2 && !key.is_empty() && !NOT_PEOPLE.contains(&key.as_str()))
        .then_some(name)
}

/// The names a text sets or labels as a person or place.
fn declared(text: &str) -> Vec<String> {
    all(&ROLE_KEY, text)
        .into_iter()
        .chain(all(&LABELLED, text))
        .filter_map(candidate)
        .collect()
}

/// Capitalised names of two words or more, with nothing saying what they are.
fn free(text: &str) -> Vec<String> {
    all(&PROPER, text)
        .into_iter()
        .filter_map(candidate)
        .filter(|name| name.contains(' '))
        .collect()
}

/// Everything that says whose video this is: its cast, script, footage and research.
fn evidence(project: &Project, heard: &Heard, research: &str) -> String {
    let mut parts: Vec<String> = vec![research.to_owned()];
    for person in &project.people {
        parts.extend([person.name.clone(), person.label.clone()]);
        parts.extend(person.names.iter().cloned());
    }
    for block in project.script.iter().flat_map(|script| &script.blocks) {
        let (notes, comments) = match block {
            ScriptBlock::Narration {
                text,
                notes,
                comments,
                ..
            } => {
                parts.push(text.clone());
                (notes, comments)
            }
            ScriptBlock::Footage {
                notes, comments, ..
            } => (notes, comments),
        };
        parts.extend(notes.iter().cloned());
        for comment in comments {
            parts.extend(comment.on.clone());
            parts.push(comment.text.clone());
        }
    }
    for words in heard.values() {
        parts.extend(words.speakers.values().cloned());
        let said: Vec<&str> = words.words.iter().map(|word| word.text.as_str()).collect();
        parts.push(said.join(" "));
    }
    comparable(&parts.join("\n"))
}

fn foreign(
    project: &Project,
    shown: &[Shown],
    heard: &Heard,
    research: &str,
    others: &HashSet<String>,
) -> Vec<Value> {
    let mut own: Option<String> = None;
    let mut issues = Vec::new();
    for item in shown {
        let named = declared(&item.text).into_iter().chain(
            free(&item.text)
                .into_iter()
                .filter(|name| others.contains(&comparable(name))),
        );
        let mut found: Vec<String> = Vec::new();
        for name in named {
            let key = comparable(&name);
            let own = own.get_or_insert_with(|| evidence(project, heard, research));
            if !says(own, &key) && !found.iter().any(|one| comparable(one) == key) {
                found.push(name);
            }
        }
        if found.is_empty() {
            continue;
        }
        let more = found.len().saturating_sub(5);
        found.truncate(5);
        let mut fields = json!({
            "names": found,
            "fix": format!("this graphic names {}, which this video's cast, script and evidence never name; replace them with this case's people and places or rebuild the graphic, never reuse another project's graphic with its case content still in it", found.join(", ")),
        });
        if let Some(fields) = fields.as_object_mut().filter(|_| more > 0) {
            fields.insert("more".to_owned(), json!(more));
        }
        issues.push(item.issue("graphic_foreign_names", fields));
    }
    issues
}

/// Names from a channel's other edits, and when they were read.
type Roster = (Instant, Arc<HashSet<String>>);

static OTHERS: LazyLock<Mutex<HashMap<String, Roster>>> = LazyLock::new(Mutex::default);

/// The names the channel's other edits gave when last read; none until they have been. Read again in the background
/// past `KEPT`, one read a channel at a time; one that fails keeps what was known.
pub fn others(app: &Arc<App>, project: &Project) -> Arc<HashSet<String>> {
    let Some(channel) = project
        .channel
        .clone()
        .filter(|channel| !channel.is_empty())
    else {
        return Arc::default();
    };
    let mut kept = OTHERS.lock();
    let known = kept.get(&channel).cloned();
    if let Some((at, names)) = &known {
        if at.elapsed() < KEPT {
            return Arc::clone(names);
        }
    }
    let names = known.map(|(_, names)| names).unwrap_or_default();
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return names;
    };
    let app = Arc::clone(app);
    // Marked read now, so a second audit doesn't start it again.
    kept.insert(channel.clone(), (Instant::now(), Arc::clone(&names)));
    let id = project.id.clone();
    runtime.spawn(async move {
        let found = named_elsewhere(&app, &id).await;
        if let Some(found) = found {
            OTHERS
                .lock()
                .insert(channel, (Instant::now(), Arc::new(found)));
        }
    });
    names
}

/// The people and research names of the channel's newest other edits.
pub async fn named_elsewhere(app: &Arc<App>, project: &str) -> Option<HashSet<String>> {
    let edits = crate::channel_uses::channel_edits(app, project)
        .await
        .ok()?
        .edits;
    let own = Arc::clone(app);
    crate::mcp::tools::common::blocking(move || {
        let mut out = HashSet::new();
        for edit in edits {
            let cast = edit.project.people.iter().flat_map(|person| {
                [person.name.clone(), person.label.clone()]
                    .into_iter()
                    .chain(person.names.clone())
            });
            let listed = crate::mcp::tools::hearing::case_names(&own, &edit.id);
            for name in cast.chain(listed) {
                out.insert(comparable(&clean_name(&name)));
            }
        }
        out.remove("");
        Ok(out)
    })
    .await
    .ok()
}

/// The names kept for this case and its research's articles, as text.
pub fn research(app: &App, project: &str) -> String {
    let mut out = crate::mcp::tools::hearing::case_names(app, project);
    for article in crate::research::articles(app.store.home(), project) {
        for key in ["title", "text"] {
            let text = article.get(key).and_then(Value::as_str);
            out.extend(text.map(str::to_owned));
        }
    }
    out.join("\n")
}

// ----------------------------------------------------------------- small type

/// The type sizes an effect's code sets in pixels.
fn font_sizes(code: &str) -> Vec<f64> {
    [&CSS_SIZE, &SCRIPT_SIZE, &FONT_SIZE]
        .into_iter()
        .flat_map(|regex| all(regex, code))
        .filter_map(|size| size.parse().ok())
        .filter(|size| *size > 0.0)
        .collect()
}

fn small_type(view: &View, pages: &HashMap<String, String>) -> Vec<Value> {
    let at_1080 = view.frame().1 / 1080.0;
    effects(view)
        .into_iter()
        .filter_map(|(effect, clip)| {
            let smallest = font_sizes(pages.get(effect)?)
                .into_iter()
                .reduce(f64::min)?
                / at_1080;
            (smallest < SMALLEST).then(|| {
                json!({
                    "kind": "effect_small_text", "clip": clip.id, "effect": effect, "start": clip.start, "size": one(smallest), "at_least": SMALLEST,
                    "fix": "this graphic sets type smaller than 20 px at 1080p, unreadable on a phone: make that text at least 20 px in its code (or remove it if it isn't meant to be read)",
                })
            })
        })
        .collect()
}

/// `pages`: each effect's scene.html by name. `others`: the names the channel's other edits give.
pub fn issues(
    view: &View,
    pages: &HashMap<String, String>,
    heard: &Heard,
    research: &str,
    others: &HashSet<String>,
) -> Vec<Value> {
    let shown = graphics(view, pages);
    let mut issues = verdicts(view.project, &shown);
    issues.extend(foreign(view.project, &shown, heard, research, others));
    issues.extend(small_type(view, pages));
    issues
}
