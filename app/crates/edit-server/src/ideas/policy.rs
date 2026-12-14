//! What an idea's titles, thumbnail guide and summary keep to (ideas/policy.ts), checked in code beside what the
//! channel is taught in its Ideas lane: the banned word and punctuation, never a quoted spoken line, the length the
//! team's approved titles run, one title never twice. A tool refuses what breaks them and says why, so Claude fixes it
//! in the same turn.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::re;
use crate::team_docs::{matches, replaced};

/// A title's words.
pub fn words_in(title: &str) -> usize {
    title.split_whitespace().count()
}

/// Length as JavaScript counts it (UTF-16 units).
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// One title's identity: two titles differing only in case or punctuation are the same title.
pub fn identity(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter(|char| char.is_alphabetic() || char.is_numeric())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LengthStyle {
    pub sample_size: usize,
    pub typical_words: [usize; 2],
    pub typical_characters: [usize; 2],
    pub max_words: usize,
    pub max_characters: usize,
}

/// The usual and longest lengths of the approved titles, unusually long ones left out.
pub fn length_style(examples: &[String]) -> Option<LengthStyle> {
    let mut unique: Vec<(String, String)> = Vec::new();
    for value in examples {
        let title = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if !title.chars().any(char::is_alphabetic) {
            continue;
        }
        let key = title.to_lowercase();
        match unique.iter_mut().find(|(one, _)| *one == key) {
            Some(slot) => slot.1 = title,
            None => unique.push((key, title)),
        }
    }
    if unique.is_empty() {
        return None;
    }
    let mut words: Vec<usize> = unique.iter().map(|(_, title)| words_in(title)).collect();
    let mut characters: Vec<usize> = unique.iter().map(|(_, title)| js_len(title)).collect();
    words.sort_unstable();
    characters.sort_unstable();
    let at = |values: &[usize], fraction: f64| -> usize {
        let index = ((values.len().saturating_sub(1)) as f64 * fraction).floor() as usize;
        values.get(index).copied().unwrap_or(0)
    };
    let top = if unique.len() < 3 { 1.0 } else { 0.9 };
    Some(LengthStyle {
        sample_size: unique.len(),
        typical_words: [at(&words, 0.25), at(&words, 0.75)],
        typical_characters: [at(&characters, 0.25), at(&characters, 0.75)],
        max_words: at(&words, top),
        max_characters: at(&characters, top).min(120),
    })
}

/// A title as written: no bullet or number before it, no quotes or backticks around the whole of it (a quoted word in
/// it stays), one space between words.
pub fn clean_title(title: &str) -> String {
    let mut text = replaced(re!(r"^(?:[-*•]|\d+[.)])\s+"), title.trim(), "")
        .trim()
        .to_owned();
    while let Some(wrapped) =
        re!(r#"(?s)^([`"“”'])(.*)([`"“”'])$"#).and_then(|re| re.captures(&text))
    {
        let inner = wrapped.get(2).map_or("", |one| one.as_str());
        if inner.contains(['`', '"', '“', '”']) {
            break;
        }
        text = inner.trim().to_owned();
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The quoted runs of a title: `"…"`/`“…”` anywhere, `'…'`/`‘…’` after a space or the start and before a space,
/// punctuation or the end.
fn quoted(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(re) = re!(r#"["“”]([^"“”]+)["“”]|(?:^|\s)['‘]([^'’]+)['’]"#) else {
        return out;
    };
    let mut at = 0;
    while let Some(found) = re.captures_at(text, at) {
        let Some(whole) = found.get(0) else { break };
        if let Some(double) = found.get(1) {
            out.push(double.as_str().to_owned());
            at = whole.end();
            continue;
        }
        let after = text.get(whole.end()..).and_then(|rest| rest.chars().next());
        if after.is_none_or(|char| char.is_whitespace() || ",.!?".contains(char)) {
            if let Some(single) = found.get(2) {
                out.push(single.as_str().to_owned());
            }
            at = whole.end();
        } else {
            at = whole.start()
                + text
                    .get(whole.start()..)
                    .and_then(|rest| rest.chars().next())
                    .map_or(1, char::len_utf8);
        }
    }
    out
}

/// What's wrong with a title, or None.
pub fn title_problem(title: &str, style: Option<&LengthStyle>) -> Option<String> {
    let text = title.trim();
    if text.is_empty() {
        return Some("is empty".to_owned());
    }
    if matches(
        re!(r"(?i)^(?:case|titles?|niche|thumbnail(?: guide)?|summary)\s*:"),
        text,
    ) {
        return Some("is a label, not a title".to_owned());
    }
    if matches(re!(r"(?i)s\W*u\W*i\W*c\W*i\W*d"), text) {
        return Some("uses the word suicide, which a title never does (write from the people, the scene, the discovery or the consequence)".to_owned());
    }
    // Compound hyphens (18-Year-Old, Ex-Girlfriend) are fine; a dash splitting the title never is.
    if text.contains(['–', '—']) || matches(re!(r"\s-|-\s"), text) {
        return Some("is split with a dash".to_owned());
    }
    if quoted(text).iter().any(|one| words_in(one) > 3) {
        return Some(
            "quotes a spoken line (drop the quote and keep the rest of the sentence)".to_owned(),
        );
    }
    let max_characters = style.map_or(120, |style| style.max_characters);
    if js_len(text) > max_characters {
        return Some(format!(
            "is {} characters; the team's approved titles run to {max_characters}",
            js_len(text)
        ));
    }
    if let Some(style) = style {
        if words_in(text) > style.max_words {
            return Some(format!(
                "is {} words; the team's approved titles run to {}",
                words_in(text),
                style.max_words
            ));
        }
    }
    None
}

/// A thumbnail guide as the board writes it: the note's first letter lowercase.
pub fn clean_guide(guide: &str) -> String {
    let text = guide.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The pieces of `text` split where a `.`, `!` or `?` is followed by whitespace and then a character `next` allows.
fn sentences(text: &str, next: impl Fn(char) -> bool) -> usize {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while let Some(&(at, char)) = chars.get(index) {
        if matches!(char, '.' | '!' | '?') {
            let mut ahead = index + 1;
            while chars.get(ahead).is_some_and(|(_, one)| one.is_whitespace()) {
                ahead += 1;
            }
            if ahead > index + 1 {
                if let Some(&(_, following)) = chars.get(ahead) {
                    if next(following) {
                        let end = at + char.len_utf8();
                        pieces.push(text.get(start..end).unwrap_or(""));
                        start = chars.get(ahead).map_or(text.len(), |(at, _)| *at);
                        index = ahead;
                        continue;
                    }
                }
            }
        }
        index += 1;
    }
    pieces.push(text.get(start..).unwrap_or(""));
    pieces.iter().filter(|one| !one.trim().is_empty()).count()
}

/// What's wrong with a thumbnail guide, or None: lowercase edits to the base and its caption in quotes.
pub fn guide_problem(guide: &str, frames: usize) -> Option<String> {
    let text = guide.trim();
    if text.is_empty() {
        return Some("is empty".to_owned());
    }
    // A frame of the video taken is a line of its own.
    let most = 600 + 120 * frames;
    if js_len(text) > most {
        return Some(format!(
            "is over {most} characters: write the editor's instructions, not a brief"
        ));
    }
    // The caption is in quotes, its own capitals.
    let outside = replaced(re!(r#"[“"][^”"]*[”"]"#), text, "");
    if sentences(&outside, |char| !char.is_whitespace()) > 4 + frames {
        return Some("is more than where the subject's picture comes from, the subject, the scene and the caption".to_owned());
    }
    // Acronyms (POV, CCTV, GPS) are fine; a capitalized word is a name or a sentence's start.
    if let Some(re) = re!(r"\b[A-Z][a-z]+\b") {
        let named: Vec<&str> = re.find_iter(&outside).map(|one| one.as_str()).collect();
        if !named.is_empty() {
            return Some(format!(
                "has {} in capitals: write it in lowercase (only the caption, in quotes, keeps its own)",
                named.iter().take(3).copied().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    if frames == 0
        && matches(
            re!(r"(?i)\b(?:crop|close-?up|camera angle|lighting|lens|zoom)\b"),
            &outside,
        )
    {
        return Some(
            "gives camera, crop or lighting directions, which a guide never does".to_owned(),
        );
    }
    if matches(re!(r"(?i)\bblurr(?:ed|y|ing)\b"), &outside) {
        return Some("has someone blurred, and thumbnails never have blurred faces: describe them as they should look (“holding the baby”)".to_owned());
    }
    if matches(
        re!(
            r"(?i)\b(?:look|looks|looking|stare|stares|staring|gaze|gazes|gazing)\s+(?:straight\s+|directly\s+|right\s+)?(?:in(?:to)?|at|down)\s+(?:the\s+)?(?:camera|lens|viewer)\b"
        ),
        &outside,
    ) {
        return Some("has the subject looking into the camera, which the team never wants: have them “look into the eyes of the POV” or “look just above the camera”".to_owned());
    }
    if matches(re!(r"(?i)\bmid-?sentence\b"), &outside) {
        return Some("says mid-sentence: say what the editor can make (“with her mouth a bit open, almost like she is talking”)".to_owned());
    }
    if matches(
        re!(
            r"(?i)\b(?:remove|delete|take out|hide|blur|clean up)\b[^.]*\b(?:subtitles?|captions?|overlays?|watermarks?|timestamps?|logos?)\b"
        ),
        &outside,
    ) {
        return Some("says to remove the video's subtitles or overlays: the editor always does, so leave it out".to_owned());
    }
    if let Some(re) = re!(r#"(?i)\b(?:add|to)\s+[“"]([^”"]+)[”"]"#) {
        for added in re.captures_iter(text) {
            let words = added.get(1).map_or("", |one| one.as_str());
            let capitals = words.chars().filter(char::is_ascii_uppercase).count();
            if capitals >= 2 && words == words.to_uppercase() {
                let mut chars = words.chars();
                let calm: String = chars.next().map_or_else(String::new, |first| {
                    first.to_string() + &chars.as_str().to_lowercase()
                });
                return Some(format!("adds “{words}” in capitals: the team rarely writes text in all caps (“{calm}”), and most thumbnails have none"));
            }
        }
    }
    None
}

/// Whether the guide says where the editor gets the subject's picture, as the tool was told.
pub fn source_problem(guide: &str, from: &str) -> Option<String> {
    let text = guide.to_lowercase();
    let said = match from {
        "video" => (
            matches(re!(r"\b(?:first|second|third|fourth) frame\b"), &text),
            "doesn't say which frame the subject comes from (“take the father from the second frame.”)",
        ),
        "picture" => (
            matches(re!(r"\b(?:first|second|third|fourth) picture\b"), &text),
            "doesn't say which picture the subject comes from (“take the mother from the second picture.”)",
        ),
        "case_thumbnail" => (
            matches(re!(r"\bfrom the original thumbnail\b"), &text),
            "doesn't say to take the subject from the original thumbnail (“take the woman from the original thumbnail.”)",
        ),
        _ => (
            matches(re!(r"\bfind (?:an? )?(?:image|picture|photo) of\b"), &text),
            "doesn't say to find an image of the subject (“find an image of the woman.”)",
        ),
    };
    (!said.0).then(|| said.1.to_owned())
}

/// Whether the guide describes the look of a subject whose picture the editor is given: only "find an image of…"
/// needs the subject's look written.
pub fn look_problem(guide: &str, from: &str) -> Option<String> {
    if from == "find" {
        return None;
    }
    let outside = replaced(re!(r#"[“"][^”"]*[”"]"#), guide, "");
    let said = re!(r"(?i)\bmake (?:the [a-z' -]{1,30}?|her|him|them) (?:an?|into an?) [^.]*?\b(?:man|woman|girl|boy|teen|teenager|child|kid|person|lady|guy|mother|father|mom|dad)\b[^.]*")
        .and_then(|re| re.find(&outside))?;
    let given = if from == "video" {
        "a frame"
    } else {
        "the original thumbnail"
    };
    let line = format!(
        "describes how the subject looks (“{}”), but the editor takes them from {given}, which shows it: say only what changes",
        said.as_str().trim()
    );
    Some(if from == "picture" {
        line.replacen(
            "from the original thumbnail, which",
            "from a picture you were given, which",
            1,
        )
    } else {
        line
    })
}

/// How the card's frames are named, in the order they're shown.
pub const ORDINALS: [&str; 4] = ["first", "second", "third", "fourth"];

fn names(text: &str, ordinal: &str, noun: &str) -> bool {
    regex::Regex::new(&format!(r"\b{ordinal} {noun}\b")).is_ok_and(|re| re.is_match(text))
}

/// Whether the guide names each frame it takes by its place on the card, and only those: never by its time.
pub fn frames_problem(guide: &str, nouns: &[&str]) -> Option<String> {
    let text = guide.to_lowercase();
    if matches(re!(r"\bframes? at \d"), &text) {
        return Some("names a frame by its time: name it by its place on the card (“use the first frame as the base.”, “take the father from the second frame.”)".to_owned());
    }
    let missing = nouns.iter().enumerate().find(|(index, noun)| {
        ORDINALS
            .get(*index)
            .is_none_or(|ordinal| !names(&text, ordinal, noun))
    });
    if let Some((index, noun)) = missing {
        let name = format!("{} {noun}", ORDINALS.get(index).unwrap_or(&"next"));
        let first = nouns.first().copied().unwrap_or("frame");
        return Some(format!("doesn't say what the {name} is for (“use the first {first} as the base.” or “take the father from the {name}.”)"));
    }
    for (index, one) in ORDINALS.iter().enumerate() {
        let named = ["frame", "picture"]
            .into_iter()
            .find(|noun| nouns.get(index) != Some(noun) && names(&text, one, noun));
        let Some(named) = named else { continue };
        if let Some(noun) = nouns.get(index) {
            return Some(format!(
                "names the {one} {named}, but the card's {one} is a {noun}"
            ));
        }
        let all = if nouns.iter().all(|noun| Some(noun) == nouns.first()) {
            nouns.first().copied().unwrap_or(named)
        } else {
            "picture"
        };
        let has = match nouns.len() {
            0 => format!("no {named}s"),
            1 => format!("one {all}"),
            count => format!("{count} {all}s"),
        };
        return Some(format!("names the {one} {named}, but the card has {has}"));
    }
    None
}

/// What's wrong with a summary, or None: one compact paragraph of 35–55 words, at most three sentences.
pub fn summary_problem(summary: &str) -> Option<String> {
    let text = summary.trim();
    if text.is_empty() {
        return Some("is empty".to_owned());
    }
    if matches(re!(r"\n\s*\n"), text) {
        return Some("is more than one paragraph".to_owned());
    }
    if words_in(text) > 65 {
        return Some(format!(
            "is {} words; a summary is one compact paragraph of 35–55",
            words_in(text)
        ));
    }
    if sentences(text, |char| {
        char.is_ascii_uppercase() || char.is_ascii_digit()
    }) > 3
    {
        return Some("is more than three sentences".to_owned());
    }
    None
}

// ------------------------------------------------------------------------------------------------ closest titles

const STOP: [&str; 38] = [
    "the", "a", "an", "and", "or", "to", "in", "on", "at", "by", "for", "from", "with", "of",
    "his", "her", "their", "she", "he", "they", "this", "that", "after", "before", "while", "then",
    "was", "were", "is", "are", "it", "as", "into", "out", "not", "just", "how", "police",
];
const STOP_MORE: [&str; 6] = [
    "interrogation",
    "interview",
    "full",
    "video",
    "footage",
    "bodycam",
];

/// A word's stem as the title references grouped them.
fn normal(word: &str) -> String {
    let starts = |prefixes: &[&str]| prefixes.iter().any(|one| word.starts_with(one));
    let named = [
        (
            &["steal", "stole", "stolen", "shoplift", "thief", "theft"][..],
            "theft",
        ),
        (&["beat", "beaten"][..], "beat"),
        (&["attack", "assault", "abuse", "abus"][..], "assault"),
        (&["tortur"][..], "torture"),
        (&["stab"][..], "stab"),
        (&["kill", "murder"][..], "kill"),
        (&["abandon", "neglect"][..], "neglect"),
        (&["kidnap", "abduct"][..], "kidnap"),
        (
            &[
                "kid", "child", "children", "toddler", "baby", "babies", "newborn", "infant",
            ][..],
            "child",
        ),
        (&["mom", "mother", "mum"][..], "mother"),
        (&["dad", "father"][..], "father"),
        (&["wife", "husband", "spouse"][..], "spouse"),
        (&["girlfriend", "boyfriend", "fianc"][..], "partner"),
        (
            &["cop", "cops", "officer", "deputy", "detective", "sheriff"][..],
            "officer",
        ),
    ];
    for (prefixes, stem) in named {
        if starts(prefixes) {
            return stem.to_owned();
        }
    }
    if starts(&["teen", "teenager", "year"]) {
        return if word.starts_with("teen") {
            "teen".to_owned()
        } else {
            word.to_owned()
        };
    }
    for suffix in ["ing", "ed", "s"] {
        if let Some(stem) = word.strip_suffix(suffix) {
            return stem.to_owned();
        }
    }
    word.to_owned()
}

fn terms(value: &str) -> HashSet<String> {
    value
        .to_lowercase()
        .split(|char: char| !(char.is_ascii_lowercase() || char.is_ascii_digit()))
        .filter(|word| word.len() >= 3 && !STOP.contains(word) && !STOP_MORE.contains(word))
        .map(normal)
        .collect()
}

const ACTIONS: [&str; 12] = [
    "theft", "beat", "assault", "torture", "stab", "kill", "neglect", "kidnap", "shoot", "drown",
    "poison", "crash",
];
const ROLES: [&str; 7] = [
    "mother", "father", "spouse", "partner", "child", "teen", "officer",
];

/// The approved titles closest to a case (its source's title and the start of its description), most alike first:
/// rare shared words count more, the act most, and a family relationship the case doesn't name never pulls a title in.
pub fn closest(
    titles: &[String],
    source_title: &str,
    description: &str,
    limit: usize,
) -> Vec<String> {
    let indexed: Vec<(&String, HashSet<String>)> =
        titles.iter().map(|title| (title, terms(title))).collect();
    let mut frequency: HashMap<&str, usize> = HashMap::new();
    for (_, words) in &indexed {
        for word in words {
            *frequency.entry(word.as_str()).or_default() += 1;
        }
    }
    let from_title = terms(source_title);
    let start = String::from_utf16_lossy(&description.encode_utf16().take(280).collect::<Vec<_>>());
    let mut query = from_title.clone();
    query.extend(terms(&start));
    let acts: Vec<&String> = from_title
        .iter()
        .filter(|word| ACTIONS.contains(&word.as_str()))
        .collect();
    let mut scored: Vec<(&String, f64)> = indexed
        .iter()
        .map(|(title, words)| {
            let mut score = 0.0;
            for word in &query {
                if !words.contains(word) {
                    continue;
                }
                let count = frequency.get(word.as_str()).copied().unwrap_or(0);
                let weight = ((indexed.len() + 1) as f64 / (count + 1) as f64).ln() + 1.0;
                let role = if ROLES.contains(&word.as_str()) {
                    1.3
                } else {
                    1.0
                };
                let titled = if from_title.contains(word) { 2.0 } else { 0.35 };
                score += weight * role * titled;
            }
            for act in &acts {
                if words.contains(*act) {
                    score += 8.0;
                }
            }
            let borrowed = ["mother", "father"]
                .iter()
                .any(|one| words.contains(*one) && !query.contains(*one));
            (*title, if borrowed { score / 3.0 } else { score })
        })
        .filter(|(_, score)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored
        .into_iter()
        .take(limit)
        .map(|(title, _)| title.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_cleaned_and_checked() {
        assert_eq!(
            clean_title("1. \"Chill\" 16-Year-Old"),
            "\"Chill\" 16-Year-Old"
        );
        assert_eq!(clean_title("- “Mom Lies”"), "Mom Lies");
        assert_eq!(
            title_problem("Mom Lies - Police", None).as_deref(),
            Some("is split with a dash")
        );
        assert_eq!(title_problem("18-Year-Old Lies", None), None);
        assert!(title_problem("He said \"I did not do it at all\"", None)
            .unwrap()
            .starts_with("quotes"));
        assert!(title_problem("Mom's 'Quiet Night' Ends", None).is_none());
        assert!(title_problem("Su icide note", None)
            .unwrap()
            .contains("suicide"));
    }

    #[test]
    fn guides_are_checked() {
        assert_eq!(
            clean_guide("  Take the woman   from it."),
            "take the woman from it."
        );
        assert!(guide_problem("take Sarah from the thumbnail.", 0)
            .unwrap()
            .contains("Sarah"));
        assert!(guide_problem(
            "take the woman from the original thumbnail. change the text to “HE KNEW”.",
            0
        )
        .unwrap()
        .contains("all caps"));
        assert_eq!(
            guide_problem(
                "take the woman from the original thumbnail. change the text to “he knew”.",
                0
            ),
            None
        );
        assert_eq!(
            source_problem("take the father from the second frame.", "video"),
            None
        );
        assert!(
            frames_problem("use the first frame as the base.", &["frame", "frame"])
                .unwrap()
                .contains("second frame")
        );
        assert_eq!(
            frames_problem(
                "use the first frame as the base. take the dad from the second frame.",
                &["frame", "frame"]
            ),
            None
        );
        assert!(look_problem("make the mom a young woman in a grey top.", "video").is_some());
    }

    #[test]
    fn summaries_and_closest() {
        assert!(summary_problem("One. Two. Three. Four.").is_some());
        assert_eq!(summary_problem("One. Two. Three."), None);
        let titles = vec![
            "Mom Kills Her Toddler".to_owned(),
            "Man Steals A Car".to_owned(),
            "Dad Stabs Neighbor".to_owned(),
        ];
        assert_eq!(
            closest(&titles, "Mother killed child", "", 2)[0],
            "Mom Kills Her Toddler"
        );
        let style = length_style(&titles).unwrap();
        assert_eq!(style.sample_size, 3);
        assert_eq!(style.max_words, 4);
    }
}
