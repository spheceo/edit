//! A channel's script styles (script_styles.ts). A style is a lesson of the channel's Script lane named `style-<name>`,
//! learned from references (`style_learn`): its guide, then the references themselves as examples. A script names its
//! style (`style`); one that names none is written in the channel's default (`style-default`, whose text is a style's
//! name), and the other styles stay out of its instructions. Pure: `crate::lanes` reads the lessons and says them.

use std::sync::OnceLock;

use regex::Regex;

use crate::skills::Skill;
use crate::teaching::js_len;

pub const PREFIX: &str = "style-";
/// The lesson that names the channel's default style (its text is the style's name).
pub const DEFAULT: &str = "style-default";
/// How long a style may be: its guide and its examples (newest first; older ones give way).
pub const MOST: usize = 90_000;
/// How long its guide may be.
pub const GUIDE_MOST: usize = 9_000;
const EXAMPLE_HEAD: &str = "\n\n## Example: ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Style {
    /// Its lesson's name, `style-<slug>`.
    pub name: String,
    pub title: String,
    pub guide: String,
    /// Its references, each "<what it is>\n<the script>", newest first.
    pub examples: Vec<String>,
}

pub fn is_style(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// A style's lesson name from what someone calls it ("Dr Insanity" → style-dr-insanity); "" when that names none.
pub fn name_for(said: &str) -> String {
    let said = said.trim().to_lowercase();
    let said = said.strip_prefix(PREFIX).unwrap_or(&said);
    let mut slug = String::new();
    for char in said.chars() {
        if char.is_ascii_lowercase() || char.is_ascii_digit() {
            slug.push(char);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_end_matches('-').chars().take(50).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() || slug == "default" {
        String::new()
    } else {
        format!("{PREFIX}{slug}")
    }
}

/// A style lesson as it's kept: "# Title", its guide, then "## Example: …" for each reference.
pub fn parse(skill: &Skill) -> Style {
    let mut pieces = skill.text.trim().split(EXAMPLE_HEAD);
    let head = pieces.next().unwrap_or_default();
    let (first, rest) = head.split_once('\n').unwrap_or((head, ""));
    let titled = first
        .strip_prefix('#')
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map(str::trim)
        .filter(|title| !title.is_empty());
    Style {
        name: skill.name.clone(),
        title: titled.map_or_else(
            || {
                skill
                    .name
                    .strip_prefix(PREFIX)
                    .unwrap_or(&skill.name)
                    .replace('-', " ")
            },
            str::to_owned,
        ),
        guide: if titled.is_some() { rest } else { head }.trim().to_owned(),
        examples: pieces
            .map(str::trim)
            .filter(|one| !one.is_empty())
            .map(str::to_owned)
            .collect(),
    }
}

/// `text` cut to its first `most` characters at a word's end.
fn cut_at_word(text: &str, most: usize) -> String {
    let cut: String = text.chars().take(most).collect();
    match cut.rfind(char::is_whitespace) {
        Some(at) => cut.get(..at).unwrap_or(&cut).trim_end().to_owned(),
        None => cut,
    }
}

/// A style's text: its guide whole, then as many examples as fit (newest first), each cut to fit only when it alone
/// is over.
pub fn compose(title: &str, guide: &str, examples: &[String], most: usize) -> String {
    let mut text = format!("# {}\n\n{}", title.trim(), guide.trim());
    for example in examples {
        let room = most.saturating_sub(js_len(&text) + js_len(EXAMPLE_HEAD));
        if room < 2_000 {
            break;
        }
        let whole = example.trim();
        text.push_str(EXAMPLE_HEAD);
        if js_len(whole) <= room {
            text.push_str(whole);
        } else {
            text.push_str(&cut_at_word(whole, room - 40));
            text.push_str("\n… (the rest left out for room)");
        }
    }
    text
}

/// The styles among a lane's lessons.
pub fn styles_in(lessons: &[Skill]) -> Vec<Style> {
    lessons
        .iter()
        .filter(|one| is_style(&one.name) && one.name != DEFAULT)
        .map(parse)
        .collect()
}

/// The channel's default style's name: the one `style-default` names, else its only style when nothing else of its
/// scripts is taught (a channel taught by a reference alone is written in it). `beside`: its scripts are taught
/// otherwise too, in words the lessons don't hold (the Script lane's style on the channel's page, or its group's).
pub fn default_in(lessons: &[Skill], beside: bool) -> Option<String> {
    let styles: Vec<&Skill> = lessons
        .iter()
        .filter(|one| is_style(&one.name) && one.name != DEFAULT)
        .collect();
    let named = lessons
        .iter()
        .find(|one| one.name == DEFAULT)
        .map(|one| one.text.trim())
        .unwrap_or_default();
    if !named.is_empty() && styles.iter().any(|one| one.name == named) {
        return Some(named.to_owned());
    }
    let others = lessons.iter().any(|one| !is_style(&one.name));
    match styles.as_slice() {
        [only] if !others && !beside => Some(only.name.clone()),
        _ => None,
    }
}

/// The style a script is written in: the one it names (by name, or as said), else the channel's default.
pub fn chosen(lessons: &[Skill], picked: Option<&str>, beside: bool) -> Option<Style> {
    let styles = styles_in(lessons);
    let by_name = |name: &str| styles.iter().find(|one| one.name == name).cloned();
    picked
        .map(str::trim)
        .filter(|picked| !picked.is_empty())
        .and_then(|picked| {
            if is_style(picked) {
                by_name(picked)
            } else {
                by_name(&name_for(picked))
            }
        })
        .or_else(|| default_in(lessons, beside).and_then(|name| by_name(&name)))
}

fn plain(text: &str) -> String {
    text.to_lowercase()
        .split(|char: char| !(char.is_ascii_lowercase() || char.is_ascii_digit()))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Words just before a style's name that turn it away ("not Documentary", "instead of the old one").
fn turned_away(before: &str) -> bool {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| {
            Regex::new(r"\b(not|no|never|without|instead of|rather than|except|than|drop|avoid|skip|stop using|away from|no more|((do|does|did|should|would|could) not|don t|dont|doesn t|won t|never|not) (use|using|go with|want|write in|write it in|do|pick|choose)( it)?( in)?)( the| a| our| that| this| its| any)?\s*$").ok()
        })
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(before))
}

/// Where `said` asks for these words, each [from, to), never where they're turned away. A name under three letters
/// ("TV") counts only said as a style ("the TV style").
fn asked(said: &str, words: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    if words.is_empty() {
        return found;
    }
    let wanted = format!(" {words} ");
    let mut from = 0;
    while let Some(at) = said
        .get(from..)
        .and_then(|rest| rest.find(&wanted))
        .map(|at| at + from)
    {
        let end = at + wanted.len();
        let short = words.len() < 3
            && !said
                .get(end - 1..)
                .is_some_and(|rest| rest.starts_with(" style "));
        let before = said
            .get(at.saturating_sub(24)..=at)
            .unwrap_or_default()
            .trim_end();
        if !short && !turned_away(before) {
            found.push((at, end));
        }
        from = at + 1;
    }
    found
}

/// The style a note asks for by its title or name ("…in the Dr Insanity style"), or None: a style named only to be
/// turned away isn't asked for, and two asked for at once is none (the saved one stays).
pub fn named_in(lessons: &[Skill], note: &str) -> Option<Style> {
    let said = format!(" {} ", plain(note));
    let hits: Vec<(Style, Vec<(usize, usize)>)> = styles_in(lessons)
        .into_iter()
        .filter_map(|one| {
            let mut names = vec![
                plain(&one.title),
                plain(one.name.strip_prefix(PREFIX).unwrap_or(&one.name)),
            ];
            names.dedup();
            let at: Vec<_> = names.iter().flat_map(|name| asked(&said, name)).collect();
            (!at.is_empty()).then_some((one, at))
        })
        .collect();
    // One style's name said inside another's ("Dry" in "Dry Wit") is that one; said on its own too, it's two.
    let inside = |span: (usize, usize), other: &[(usize, usize)]| {
        other
            .iter()
            .any(|(from, to)| *from <= span.0 && span.1 <= *to && to - from > span.1 - span.0)
    };
    let mut distinct = hits.iter().enumerate().filter(|(mine, (_, at))| {
        !at.iter().all(|span| {
            hits.iter()
                .enumerate()
                .any(|(other, (_, theirs))| other != *mine && inside(*span, theirs))
        })
    });
    match (distinct.next(), distinct.next()) {
        (Some((_, (one, _))), None) => Some(one.clone()),
        _ => None,
    }
}

/// What a script's writer is told of its style, and of the others the channel has.
pub fn prompt(style: Option<&Style>, all: &[Style], is_default: bool) -> String {
    let mut lines = Vec::new();
    if let Some(style) = style {
        let title = &style.title;
        let mut said = format!(
            "THIS SCRIPT'S STYLE: {title}{}. Write it in this style: how the narration sounds, how it opens, how the story is laid out, and how narration and footage take turns, at the pacing measured below. Where it differs from the lessons above, the style wins for this script; the lessons still hold where it says nothing. Its examples are other videos rebuilt as scripts: they show the voice and the shape, never this case's facts, and they're never copied: no sentence of theirs, no catchphrase, no name, no channel line, sponsor read or sign-off of theirs. Write this case in that voice.\n\n## {title}: the guide\n{}",
            if is_default { " (the channel's default)" } else { "" },
            style.guide
        );
        if !style.examples.is_empty() {
            let examples: Vec<String> = style
                .examples
                .iter()
                .map(|one| format!("### {one}"))
                .collect();
            said.push_str(&format!(
                "\n\n## {title}: its examples\n{}",
                examples.join("\n\n")
            ));
        }
        lines.push(said);
    }
    let others: Vec<&str> = all
        .iter()
        .filter(|one| style.is_none_or(|style| style.name != one.name))
        .map(|one| one.title.as_str())
        .collect();
    if !others.is_empty() {
        lines.push(format!(
            "The channel's other script styles, not this script's unless the producer asks for one: {}.",
            others.join(", ")
        ));
    }
    lines.join("\n\n")
}
#[cfg(test)]
mod tests {
    use super::*;

    fn lesson(name: &str, text: &str) -> Skill {
        Skill::new(name, text)
    }

    fn both() -> Vec<Skill> {
        vec![
            lesson(
                "style-dr-insanity",
                &compose(
                    "Dr Insanity",
                    "Calm, clinical voice.",
                    &["a ref\n[0:00] NARRATION\nHe knew.".to_owned()],
                    MOST,
                ),
            ),
            lesson(
                "style-classic",
                &compose("Classic", "Plain storytelling.", &[], MOST),
            ),
        ]
    }

    fn title(style: Option<Style>) -> Option<String> {
        style.map(|style| style.title)
    }

    #[test]
    fn a_style_is_kept_as_its_title_guide_and_examples_and_read_back_the_same() {
        let examples = vec![
            "second ref\nwords".to_owned(),
            "first ref\nwords".to_owned(),
        ];
        let text = compose("Dr Insanity", "The guide.", &examples, MOST);
        let read = parse(&lesson("style-dr-insanity", &text));
        assert_eq!(
            (
                read.title.as_str(),
                read.guide.as_str(),
                read.examples.clone()
            ),
            ("Dr Insanity", "The guide.", examples)
        );
        // Past its most the guide stays whole, and an example too long alone is cut.
        let long = compose(
            "Long",
            "The guide.",
            &["a".repeat(6_000), "b".repeat(6_000)],
            9_000,
        );
        assert!(js_len(&long) <= 9_000);
        assert_eq!(parse(&lesson("style-long", &long)).examples.len(), 2);
        assert!(long.contains("the rest left out for room"));
        assert_eq!(name_for("Dr. Insanity"), "style-dr-insanity");
        assert_eq!(name_for("default"), "");
        assert_eq!(
            parse(&lesson("style-old-one", "Just words.")).title,
            "old one"
        );
    }

    #[test]
    fn a_script_is_written_in_the_style_it_names_else_the_channels_default() {
        let mut given = both();
        assert_eq!(
            title(chosen(&given, Some("style-classic"), false)).as_deref(),
            Some("Classic")
        );
        assert_eq!(
            title(chosen(&given, Some("Dr Insanity"), false)).as_deref(),
            Some("Dr Insanity")
        );
        // Two styles and no default: a script that names none has none.
        assert!(chosen(&given, None, false).is_none());
        given.push(lesson(DEFAULT, "style-classic"));
        assert_eq!(
            title(chosen(&given, None, false)).as_deref(),
            Some("Classic")
        );
        // A style put away falls back to the default.
        assert_eq!(
            title(chosen(&given, Some("style-gone"), false)).as_deref(),
            Some("Classic")
        );
        given.pop();
        given.push(lesson(DEFAULT, "style-gone"));
        assert!(default_in(&given, false).is_none());
        // Taught by a reference alone, that style is the channel's; with anything else beside it, only when asked.
        let only = vec![given.remove(0)];
        assert_eq!(
            default_in(&only, false).as_deref(),
            Some("style-dr-insanity")
        );
        assert!(default_in(&only, true).is_none());
        let beside = vec![only[0].clone(), lesson("names-first", "Names first.")];
        assert!(default_in(&beside, false).is_none());
    }

    #[test]
    fn a_note_names_a_style_unless_it_turns_it_away() {
        let given = both();
        let named = |note: &str| named_in(&given, note).map(|one| one.name);
        for note in [
            "Write this one in the Dr Insanity style please",
            "dr-insanity style",
        ] {
            assert_eq!(named(note).as_deref(), Some("style-dr-insanity"), "{note}");
        }
        for note in [
            "keep it classic",
            "Use Classic, not Dr Insanity",
            "rather than the Dr Insanity style, keep it classic",
            "Do not use Dr Insanity, use Classic",
        ] {
            assert_eq!(named(note).as_deref(), Some("style-classic"), "{note}");
        }
        for note in [
            "tighten the intro",
            "neoclassical",
            "mix Dr Insanity and Classic",
            "don't use the Dr Insanity style",
            "avoid Dr Insanity here",
            "we don't want Dr Insanity",
            "never write in the Dr Insanity style",
        ] {
            assert_eq!(named(note), None, "{note}");
        }
        let mut nested = vec![
            lesson("style-dry", &compose("Dry", "Flat.", &[], MOST)),
            lesson(
                "style-dry-wit",
                &compose("Dry Wit", "Flat, with jokes.", &[], MOST),
            ),
            lesson("style-tv", &compose("TV", "Broadcast.", &[], MOST)),
        ];
        let named = |given: &[Skill], note: &str| named_in(given, note).map(|one| one.name);
        assert_eq!(
            named(&nested, "in the dry wit style").as_deref(),
            Some("style-dry-wit")
        );
        assert_eq!(named(&nested, "use Dry and Dry Wit"), None);
        // A short name counts only said as a style.
        nested.extend(both());
        assert_eq!(
            named(&nested, "Write this in the TV style").as_deref(),
            Some("style-tv")
        );
        assert_eq!(named(&nested, "it was on TV last night"), None);
    }
}
