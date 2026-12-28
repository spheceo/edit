//! What a reviewer would flag on a footage script as it's saved, shown before sharing (`GET …/audit`: plan.ts
//! `audit`, house.ts `textFlags`/`paceFlags`, plan.ts `teamFlags`), and how many Letter pages its Doc runs (pages.ts
//! `pageCount`: 12 pt Arial at 1.15 on a Letter sheet's text area, a 19 pt bold heading, a timestamp line or cut-in
//! that would cross the bottom starting the next page whole; Arial's widths as Repack measured them, `arial.json`).
//!
//! A channel's script is checked only by what it was taught (its lessons say what the team flags): no flags. A
//! compilation's are the team's (dead space in teasers, an opening or a case's intro clips that run long, a case's
//! footage out of order, cut-ins that start mid-thought, intro clips that never play again) and script mode's house rules
//! (outros short and final, cut-ins in their length, no addresses, care with harm and children, no narrated
//! flashbacks, varied transitions, dated case openings, people named in full); a courtroom compilation has none. One
//! line each, said as the team's notes say it.

use crate::fields::Fields as _;
use edit_formats::JoinText as _;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde_json::{json, Value};

use super::blocks::stamp as clock;
use super::store;
use super::tidy::part_at;

const OUTRO_WORDS: usize = 45;
const CUT_IN_WORDS: usize = 65;
const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const STREETS: [&str; 11] = [
    "street",
    "avenue",
    "ave",
    "lane",
    "ln",
    "road",
    "rd",
    "drive",
    "boulevard",
    "blvd",
    "parkway",
];
const BUSINESSES: [&str; 5] = ["inn", "motel", "hotel", "school", "elementary"];
const NUMBERED: [&str; 5] = ["room", "apartment", "apt", "unit", "suite"];
const CARE: [&str; 13] = [
    "pornography",
    "porn",
    "abuse",
    "abused",
    "abusing",
    "rape",
    "raped",
    "raping",
    "sexual",
    "sexually",
    "molestation",
    "molested",
    "exploitation",
];
const YOUNG: [&str; 4] = ["child", "children", "minor", "minors"];
const BLOWS: [&str; 14] = [
    "punched",
    "punching",
    "punch",
    "slapped",
    "slapping",
    "slap",
    "kicked",
    "kicking",
    "choked",
    "choking",
    "strangled",
    "strangling",
    "beaten",
    "stomped",
];
const TELLING: [&str; 7] = [
    "to understand how",
    "to understand why",
    "it helps to go back",
    "let's go back",
    "let us go back",
    "let's rewind",
    "rewind to",
];
const NOT_PEOPLE: [&str; 22] = [
    "county",
    "city",
    "jail",
    "court",
    "police",
    "department",
    "office",
    "state",
    "prison",
    "school",
    "hospital",
    "university",
    "inn",
    "sheriff",
    "sheriff's",
    "township",
    "district",
    "center",
    "centre",
    "unit",
    "division",
    "attorney",
];
const ROLES: [&str; 11] = [
    "deputy",
    "officer",
    "detective",
    "sergeant",
    "investigator",
    "trooper",
    "lieutenant",
    "dispatcher",
    "speaker",
    "narrator",
    "unknown",
];
const NAME_OPENERS: [&str; 10] = [
    "In", "The", "On", "By", "After", "A", "An", "Both", "His", "Her",
];
const TEASER_PAUSE_MS: f64 = 1_500.0;
const OPENING_MS: f64 = 45_000.0;
const CASE_INTRO_MS: f64 = 40_000.0;
const INTRO_CLIP_MS: f64 = 8_500.0;
const FIRST_BLOCK_MS: f64 = 150_000.0;
const FILLER: [&str; 20] = [
    "um", "uh", "that's", "that", "so", "okay", "ok", "yeah", "like", "the", "a", "and", "i", "oh",
    "hey", "well", "you", "know", "mm", "hmm",
];
const MID: [&str; 12] = [
    "and", "so", "also", "then", "he", "she", "they", "it", "this", "that", "these", "those",
];
const PACE_FILLER: [&str; 17] = [
    "yeah", "yes", "no", "okay", "ok", "um", "uh", "umm", "uhh", "mm", "hmm", "mhm", "right",
    "alright", "so", "and", "but",
];
const BLOCK_MOST_MS: f64 = 200_000.0;
const BLOCK_LEAST_MS: f64 = 45_000.0;

fn not_people(word: &str) -> bool {
    NOT_PEOPLE.contains(&word)
}

/// The words of a text, bare of punctuation at their ends (apostrophes kept).
fn words_of(text: &str) -> Vec<&str> {
    text.split_whitespace()
        .map(|word| word.trim_matches(|ch: char| !(ch.is_alphanumeric() || ch == '\'')))
        .filter(|word| !word.is_empty())
        .collect()
}

fn capital(word: &str) -> bool {
    word.chars().next().is_some_and(|first| {
        first.to_lowercase().next() != Some(first) && first.to_uppercase().next() == Some(first)
    })
}

fn quote(text: &str) -> String {
    if text.chars().count() > 60 {
        format!("\"{}…\"", text.chars().take(60).collect::<String>())
    } else {
        format!("\"{text}\"")
    }
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 {
        one
    } else {
        many
    }
}

/// An address, a room or a named school, hotel or business in a cut-in.
fn places(said: &[&str], low: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for index in 1..said.len() {
        let (Some(word_low), Some(word), Some(before)) =
            (low.get(index), said.get(index), said.get(index - 1))
        else {
            continue;
        };
        let word_low = word_low.trim_end_matches('.');
        let span = |from: usize| {
            said.get(from..=index)
                .map(|all| all.join(" "))
                .unwrap_or_default()
        };
        let earlier_capital = index >= 2 && said.get(index - 2).is_some_and(|one| capital(one));
        if STREETS.contains(&word_low) && capital(before) && capital(word) {
            found.push(span(if earlier_capital {
                index - 2
            } else {
                index - 1
            }));
        }
        let previous_low = low.get(index - 1).map_or("", String::as_str);
        if BUSINESSES.contains(&word_low)
            && capital(word)
            && capital(before)
            && !not_people(previous_low)
        {
            let the = low
                .get(index.saturating_sub(2))
                .is_some_and(|one| one == "the");
            found.push(span(if earlier_capital && !the {
                index - 2
            } else {
                index - 1
            }));
        }
        if NUMBERED.contains(&previous_low)
            && word
                .chars()
                .all(|char| char.is_ascii_digit() || char.is_ascii_uppercase())
            && word.chars().any(|char| char.is_ascii_digit())
        {
            found.push(format!("{before} {word}"));
        }
    }
    found
}

/// Keep care and harm examples in narration order. All three rules use
/// the same words, including the original three-word lookback for a child.
fn wording(low: &[String], pairs: &mut Vec<String>, struck: &mut Vec<String>) -> usize {
    let mut care = 0;
    for (index, word) in low.iter().enumerate() {
        let word = word.as_str();
        if CARE.contains(&word) {
            care += 1;
        }
        if YOUNG.contains(&word) {
            let near = low
                .get(index.saturating_sub(3)..(index + 3).min(low.len()))
                .unwrap_or_default();
            if near.iter().any(|one| CARE.contains(&one.as_str())) {
                pairs.push(format!("\"{}\"", near.join(" ")));
            }
        }
        let next = low.get(index + 1).map_or("", String::as_str);
        let hit = ["hit", "hitting", "struck", "beating", "beat"].contains(&word)
            && ["in", "her", "him", "them", "the", "his", "their"].contains(&next);
        if hit || BLOWS.contains(&word) {
            let span = low
                .get(index..(index + 3).min(low.len()))
                .unwrap_or_default();
            struck.push(format!("\"{}\"", span.join(" ")));
        }
    }
    care
}

fn has_date(low: &[String]) -> bool {
    low.iter().any(|word| {
        MONTHS.contains(&word.as_str())
            || (word.len() == 4
                && (word.starts_with("19") || word.starts_with("20"))
                && word.chars().all(|char| char.is_ascii_digit()))
    })
}

/// The people the footage names, by full name: the transcript's speakers and named suspects.
fn people(script: &Value) -> Vec<Vec<String>> {
    let mut given: Vec<String> = script
        .object("speakers")
        .map(|all| {
            all.values()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    given.extend(script.strings("suspects"));
    let mut out: Vec<Vec<String>> = Vec::new();
    for one in given {
        let name = one.split('(').next().unwrap_or_default();
        let parts: Vec<_> = name.split_whitespace().map(str::to_owned).collect();
        let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
            continue;
        };
        if parts.len() < 2
            || !parts.iter().all(|part| capital(part))
            || not_people(&last.to_lowercase())
        {
            continue;
        }
        if ROLES.contains(&first.to_lowercase().as_str()) {
            continue;
        }
        crate::push_unique(&mut out, parts);
    }
    out
}

/// What a script's format is, as the checks read it.
#[derive(Clone, Debug)]
pub struct Format {
    pub(crate) kind: String,
    pub(crate) compilation: bool,
    /// A compilation titled "When…".
    pub(crate) when: bool,
    /// A channel's script: written only from what the channel was taught, none of the house's checks.
    pub(crate) taught: bool,
}

impl Format {
    pub(crate) fn foia(&self) -> bool {
        self.kind == "foia" && !self.compilation
    }

    pub(crate) fn courtroom(&self) -> bool {
        self.kind == "courtroom" && !self.compilation
    }
}

/// `formats.style`: a compilation titled "When…" opens on a hook.
fn when_style(title: &str) -> bool {
    let lower = title
        .trim_start()
        .trim_start_matches(['"', '“', '\'', '‘'])
        .to_lowercase();
    let Some(next) = lower.strip_prefix("when") else {
        return false;
    };
    next.chars()
        .next()
        .is_none_or(|char| !char.is_alphanumeric())
}

fn court_scripts(channel: &str) -> bool {
    crate::addons::of_channel(channel, "script")
        .iter()
        .any(|one| one.name == "court-script" && one.on)
}

pub(crate) fn format_of(script: &Value) -> Format {
    let channel = script.text("channel");
    let taught = !channel.is_empty();
    let kind = match script.text("kind") {
        "" => "interrogation",
        kind => kind,
    };
    let court = taught && kind == "courtroom" && court_scripts(channel);
    Format {
        kind: if taught && !court {
            "interrogation".to_owned()
        } else {
            kind.to_owned()
        },
        compilation: script.get("compilation") == Some(&json!(true)),
        when: when_style(script.text("title")),
        taught,
    }
}

pub(crate) fn courtroom_now(script: &Value) -> bool {
    if script.text("kind") != "courtroom" {
        return false;
    }
    let channel = script.text("channel");
    channel.is_empty() || court_scripts(channel)
}

/// Every cut-in's purpose, in order. `two_split`: the plan opens on an intro before its case opening.
pub(crate) fn purposes(clips: &[Value], format: &Format, two_split: bool) -> Vec<&'static str> {
    let mut bare: Vec<bool> = Vec::new();
    let mut footage = false;
    for clip in clips {
        if store::is_cut_in(clip) {
            bare.push(!footage);
            footage = false;
        } else {
            footage = true;
        }
    }
    let count = bare.len();
    let is = |at: usize| bare.get(at).copied().unwrap_or(false);
    (0..count)
        .map(|index| {
            if format.compilation {
                if is(index) {
                    return "transition";
                }
                if index == 0 {
                    return if format.when { "hook" } else { "intro" };
                }
                if index == 1 && !is(0) {
                    return if format.when {
                        "title-line"
                    } else {
                        "case-opening"
                    };
                }
                if is(index - 1) {
                    return "case-opening";
                }
                return if index == count - 1 || is(index + 1) {
                    "outro"
                } else {
                    "story-development"
                };
            }
            if index == count - 1 && index > 0 {
                return "conclusion";
            }
            if (format.kind == "foia") || format.taught {
                return match index {
                    0 if two_split => "intro",
                    0 => "case-opening",
                    1 if two_split => "case-opening",
                    _ => "story-development",
                };
            }
            if format.kind == "courtroom" {
                return if index == 0 {
                    "intro-and-case-opening"
                } else {
                    "story-development"
                };
            }
            match index {
                0 => "intro",
                1 => "case-opening",
                _ => "story-development",
            }
        })
        .collect()
}

/// A saved layout has no plan flag. The second block is a separate opening
/// only if it ends in a cut-in and every clip plays again later.
pub(super) fn opens_split(clips: &[Value], format: &Format) -> bool {
    if !format.foia() && !format.taught {
        return false;
    }
    let mut blocks = clips.splitn(3, store::is_cut_in);
    let Some(second) = blocks.nth(1).filter(|block| !block.is_empty()) else {
        return false;
    };
    let Some(rest) = blocks.next() else {
        return false;
    };
    second.iter().all(replayed_by(
        rest.iter().filter(|clip| !store::is_cut_in(clip)),
    ))
}

pub(crate) fn layout_roles(clips: &[Value], format: &Format) -> Vec<&'static str> {
    purposes(clips, format, opens_split(clips, format))
}

fn range(clip: &Value) -> String {
    format!(
        "({}-{})",
        clock(clip.number_or_zero("startMs")),
        clock(clip.number_or_zero("endMs"))
    )
}

/// At least half of an intro must play again. Count each source moment only once,
/// even when several body clips repeat it or straddle the same cut.
fn replayed_by<'a>(body: impl Iterator<Item = &'a Value>) -> impl Fn(&Value) -> bool {
    let mut spans: Vec<_> = body
        .map(|clip| (clip.number_or_zero("startMs"), clip.number_or_zero("endMs")))
        .filter(|(a, b)| b > a)
        .collect();
    spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    // Ends need not be ordered. Track the furthest end at each start to keep nested clips.
    let mut end = f64::NEG_INFINITY;
    let through: Vec<_> = spans
        .iter()
        .map(|&(_, to)| {
            end = end.max(to);
            end
        })
        .collect();
    move |clip| {
        let (from, to) = (clip.number_or_zero("startMs"), clip.number_or_zero("endMs"));
        let first = through.partition_point(|end| *end <= from);
        let mut inside: Vec<_> = spans
            .iter()
            .skip(first)
            .take_while(|(a, _)| *a < to)
            .map(|(a, b)| (a.max(from), b.min(to)))
            .filter(|(a, b)| b > a)
            .collect();
        // Sort after clipping. Ties at the left edge affect rounding at the halfway mark.
        inside.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let (mut played, mut reached) = (0.0, from);
        for (start, end) in inside {
            played += (end - start.max(reached)).max(0.0);
            reached = reached.max(end);
        }
        played * 2.0 >= to - from
    }
}

pub(super) fn unplayed<'a>(
    intros: impl Iterator<Item = &'a Value>,
    body: impl Iterator<Item = &'a Value>,
) -> Vec<String> {
    let mut intros = intros.peekable();
    if intros.peek().is_none() {
        return Vec::new();
    }
    let plays = replayed_by(body);
    intros.filter(|clip| !plays(clip)).map(range).collect()
}

struct CutIn<'a> {
    text: &'a str,
    role: &'a str,
    words: Vec<&'a str>,
}
impl CutIn<'_> {
    fn outro(&self) -> bool {
        matches!(self.role, "outro" | "conclusion")
    }
}

fn name_flags(script: &Value, cut_ins: &[CutIn<'_>], flags: &mut Vec<String>) {
    let known = people(script);
    let mut short_names = Vec::new();
    let mut late_names = Vec::new();
    for case in cut_ins.chunk_by(|_, next| next.role != "transition") {
        for person in &known {
            let (Some(first), Some(last)) = (person.first(), person.last()) else {
                continue;
            };
            let Some(line) = case.iter().find(|line| {
                line.words
                    .iter()
                    .any(|word| *word == first || word.strip_suffix("'s") == Some(first.as_str()))
            }) else {
                continue;
            };
            let full = person.join(" ");
            if line.outro() {
                late_names.push(full);
                continue;
            }
            let stem: String = last.chars().take(4).collect();
            let introduced = line.text.contains(&full)
                || line.words.windows(2).any(|pair| {
                    let [word, next] = pair else {
                        return false;
                    };
                    capital(word)
                        && capital(next)
                        && (word.starts_with(first.as_str())
                            || (stem.chars().count() == 4 && next.starts_with(&stem)))
                });
            if !introduced {
                short_names.push(full);
            }
        }
        let earlier: HashSet<_> = case
            .iter()
            .filter(|line| !line.outro())
            .flat_map(|line| line.words.iter().copied())
            .collect();
        for line in case.iter().filter(|line| line.outro()) {
            for run in line
                .words
                .split(|word| !capital(word) || not_people(&word.to_lowercase()))
            {
                let mut name = run;
                while let Some((first, rest)) = name.split_first() {
                    if !MONTHS.contains(&first.to_lowercase().as_str())
                        && !NAME_OPENERS.contains(first)
                    {
                        break;
                    }
                    name = rest;
                }
                if name.len() < 2
                    || name
                        .iter()
                        .any(|word| word.chars().count() > 2 && earlier.contains(word))
                {
                    continue;
                }
                let full = name.join(" ");
                crate::push_unique(&mut late_names, full);
            }
        }
    }
    flags.extend(edit_formats::list_note!(short_names, ", ", "People first named without their full name: {}. Introduce each person by full name, and age when the evidence gives it, the first time they matter."));
    flags.extend(edit_formats::list_note!(late_names, ", ", "People first named in an outro: {}. Introduce them where they first matter in the case; an outro only uses names the viewer knows."));
}

/// script mode's house rules on the narration.
pub(crate) fn text_flags(
    script: &Value,
    clips: &[Value],
    roles: &[&str],
    compilation: bool,
) -> Vec<String> {
    let cut_ins: Vec<_> = clips
        .iter()
        .filter(|clip| store::is_cut_in(clip))
        .zip(roles)
        .map(|(clip, &role)| {
            let text = clip.text("narration").trim();
            CutIn {
                text,
                role,
                words: words_of(text),
            }
        })
        .collect();
    let mut long_outros = Vec::new();
    let mut bare = Vec::new();
    let mut judged = Vec::new();
    let mut long = Vec::new();
    let mut named = Vec::new();
    let mut pairs = Vec::new();
    let mut heavy = Vec::new();
    let mut struck = Vec::new();
    let mut telling = Vec::new();
    let mut twice = Vec::new();
    let mut openings = HashSet::new();
    let mut undated = Vec::new();
    let exempt = [
        "intro",
        "hook",
        "title-line",
        "transition",
        "reuse-link",
        "intro-and-case-opening",
    ];

    for (index, line) in cut_ins.iter().enumerate() {
        let text = line.text;
        let lower = text.to_lowercase();
        let low: Vec<_> = line.words.iter().map(|word| word.to_lowercase()).collect();
        let count = line.words.len();
        if line.outro() {
            if count > OUTRO_WORDS {
                long_outros.push(format!("{count} words, {}", quote(text)));
            }
            if compilation && !text.is_empty() && !lower.contains("in the end") {
                bare.push(quote(text));
            }
            if text.contains("concluded that") || text.contains("determined that") {
                judged.push(quote(text));
            }
        } else if count > CUT_IN_WORDS && !exempt.contains(&line.role) && (compilation || index > 0)
        {
            long.push(format!(
                "a {} of {count} words, {}",
                line.role.replace('-', " "),
                quote(text)
            ));
        }
        named.extend(places(&line.words, &low));
        let care = wording(&low, &mut pairs, &mut struck);
        if care >= 3 {
            heavy.push(format!("{care} in {}", quote(text)));
        }
        if TELLING.iter().any(|phrase| lower.contains(phrase)) {
            telling.push(quote(text));
        }
        if compilation && line.role == "transition" && !text.is_empty() {
            let opening = low.get(..4).unwrap_or(&low).join(" ");
            if !openings.insert(opening.clone()) {
                let repeated = format!("\"{opening}…\"");
                crate::push_unique(&mut twice, repeated);
            }
        }
        if compilation && line.role == "case-opening" && !has_date(&low) {
            undated.push(quote(text));
        }
    }
    let mut flags = Vec::new();
    if !long_outros.is_empty() {
        let n = long_outros.len();
        flags.push(format!("{n} outro{} run{} over {OUTRO_WORDS} words ({}). An outro is the outcome in one or two sentences: who was arrested, charged, convicted or sentenced, without every date, count and the judge, and nothing that came after.", plural(n, "", "s"), plural(n, "s", ""), long_outros.join("; ")));
    }
    flags.extend(edit_formats::list_note!(bare, "; ", "Outros that don't open \"In the end, …\": {}. Each case's outro gives its outcome, opening \"In the end, …\"."));
    flags.extend(edit_formats::list_note!(judged, "; ", "An outro states a conclusion of guilt ({}). Keep allegations, charges and outcomes distinct: \"he was charged with…\", \"a jury found him guilty of…\"."));
    flags.extend(edit_formats::list_note!(long, "; ", "Cut-ins over {CUT_IN_WORDS} words ({}). A cut-in runs 50 to 65 words: what the viewer needs and the footage can't say, never a retelling of what it just showed."));
    flags.extend(edit_formats::list_note!(named, ", ", "Addresses or named places the story doesn't turn on: {}. Give the city, state and agency; leave out streets, room numbers, schools and businesses unless the story turns on them."));
    flags.extend(edit_formats::list_note!(pairs, ", ", "A care word beside \"child\" ({}). Never pair them: write \"images of a child\" or name the charge once in plain terms."));
    flags.extend(edit_formats::list_note!(heavy, "; ", "Care words beyond what the story needs ({}). Use sexual, rape, abuse and the like once to make the charge clear, never in a list of every count."));
    flags.extend(edit_formats::list_note!(struck, ", ", "Harm told by the blow ({}). Say what it meant (\"the baby had been hurt\"), never the blow itself."));
    flags.extend(edit_formats::list_note!(telling, "; ", "Narration about the telling ({}). Tell the story forward; when the footage jumps back, give the time and move on (\"Earlier that afternoon, …\")."));
    flags.extend(edit_formats::list_note!(
        twice,
        ", ",
        "Transitions open the same way: {}. Vary how each transition opens."
    ));
    flags.extend(edit_formats::list_note!(undated, "; ", "Case openings without a date ({}). Open on the verified date (\"On May 29, 2024, …\"); when no source gives one, say so in the report."));
    name_flags(script, &cut_ins, &mut flags);
    flags
}

/// The opening and the pacing, as the producers revised them.
pub(crate) fn pace_flags(script: &Value, clips: &[Value], single: bool) -> Vec<String> {
    let times = store::WordIndex::new(script);
    let words = store::words(script);
    let said_in = |clip: &Value| -> Vec<&str> {
        let (from, to) = (
            clip.number_or_zero("startMs") - 50.,
            clip.number_or_zero("endMs"),
        );
        times
            .indexes(|a, _| a < from, |a, _| a < to)
            .filter_map(|i| words.get(i))
            .map(|word| word.text("text"))
            .collect()
    };
    let mut flags = Vec::new();
    let footage: Vec<&Value> = clips
        .iter()
        .filter(|clip| !store::is_cut_in(clip))
        .collect();
    let parts = store::parts(script);
    let sound_only = |clip: &Value| {
        parts.iter().any(|part| {
            part.get("audio") == Some(&json!(true))
                && clip.number_or_zero("startMs") >= part.number_or_zero("startMs")
                && clip.number_or_zero("startMs")
                    < part.number_or_zero("startMs") + part.number_or_zero("durationMs")
        })
    };
    if let Some(first) = footage.first().filter(|first| sound_only(first)) {
        flags.push(format!("The video opens on a sound-only recording ({}). The first clip is the title's moment with picture: the person confronted with what the title promises; a sound-only clip can come later in the intro, with an edit note saying what it is.", quote(&said_in(first).join(" "))));
    }
    let mut blocks: Vec<(f64, f64)> = Vec::new();
    let (mut run, mut played) = ((0.0, 0.0), 0.0);
    for clip in clips {
        let length = (clip.number_or_zero("endMs") - clip.number_or_zero("startMs")).max(0.0);
        if store::is_cut_in(clip) {
            blocks.push(run);
            played += 3000.0;
            run = (0.0, played);
            continue;
        }
        run.0 += length;
        played += length;
    }
    blocks.push(run);
    let body: Vec<(f64, f64)> = blocks.iter().skip(2).copied().collect();
    let most = if single { BLOCK_MOST_MS } else { 260_000.0 };
    let long: Vec<String> = body
        .iter()
        .filter(|(ms, _)| *ms > most)
        .map(|(ms, from)| format!("{:.1} min from {}", ms / 60_000.0, clock(*from)))
        .collect();
    if !long.is_empty() {
        flags.push(format!("Footage blocks over about {} minutes ({}). Break each where the conversation turns, with a cut-in that adds what the footage can't (the people's life, the motive, what changed), early or late in the video.", if single { "three" } else { "four" }, long.join("; ")));
    }
    let total: f64 = footage
        .iter()
        .map(|clip| (clip.number_or_zero("endMs") - clip.number_or_zero("startMs")).max(0.0))
        .sum();
    if single && total >= 600_000.0 {
        let short: Vec<String> = body
            .iter()
            .take(body.len().saturating_sub(1))
            .filter(|(ms, _)| *ms > 0.0 && *ms < BLOCK_LEAST_MS)
            .map(|(ms, from)| format!("{} s from {}", (ms / 1000.0).round(), clock(*from)))
            .collect();
        flags.extend(edit_formats::list_note!(short, "; ", "Cut-ins after too little footage ({}). A cut-in needs a block worth breaking, about a minute or more: join it to the next, or move the cut-in."));
    }
    let crumbs: Vec<String> = footage
        .iter()
        .filter(|clip| {
            let said: Vec<String> = said_in(clip)
                .iter()
                .map(|word| {
                    word.to_lowercase()
                        .chars()
                        .filter(|char| char.is_alphabetic() || *char == '\'')
                        .collect()
                })
                .collect();
            !said.is_empty()
                && said.len() <= 4
                && said
                    .iter()
                    .all(|word| word.is_empty() || PACE_FILLER.contains(&word.as_str()))
        })
        .take(6)
        .map(|clip| quote(&said_in(clip).join(" ")))
        .collect();
    flags.extend(edit_formats::list_note!(
        crumbs,
        ", ",
        "Crumbs: clips of only {}. Take them out, or play the stretch around them as one range."
    ));
    crate::re!(CHILD, r"(?i)\bchild(?:ren)?\b");
    let child = clips
        .iter()
        .filter(|clip| store::is_cut_in(clip))
        .map(|clip| {
            CHILD
                .as_ref()
                .map_or(0, |re| re.find_iter(clip.text("narration")).count())
        })
        .sum::<usize>();
    if child > 0 {
        flags.push(format!("\"Child\" or \"children\" {child} time{} in the narration. Write around it where it reads as well: \"a five-year-old boy\", \"young students\", \"the young girl\".", plural(child, "", "s")));
    }
    flags
}

/// What the team flagged in past compilations that a count can find.
pub(crate) fn team_flags(script: &Value, format: &Format, clips: &[Value]) -> Vec<String> {
    if !format.compilation || format.kind == "courtroom" {
        return Vec::new();
    }
    let roles = purposes(clips, format, false);
    let length =
        |clip: &Value| (clip.number_or_zero("endMs") - clip.number_or_zero("startMs")).max(0.0);
    let times = store::WordIndex::new(script);
    let words = store::words(script);
    let parts = store::parts(script);
    let mut blocks = clips.split(store::is_cut_in);
    let opening = blocks.next().unwrap_or_default();
    let mut intros: Vec<_> = opening.iter().collect();
    let mut body = Vec::new();
    let mut last: Option<&Value> = None;
    let (mut long_intros, mut first_blocks, mut back) = (Vec::new(), Vec::new(), Vec::new());
    // Each cut-in names the block after it. Duration limits apply to closed blocks only.
    for (i, (block, &role)) in blocks.zip(&roles).enumerate() {
        let intro = matches!(role, "transition" | "intro");
        if i + 1 < roles.len() && (intro || role == "case-opening") {
            let duration: f64 = block.iter().map(length).sum();
            if let Some(first) = block.first() {
                if intro && duration > CASE_INTRO_MS {
                    long_intros.push(format!("{} from {} on", clock(duration), range(first)));
                } else if !intro && duration > FIRST_BLOCK_MS {
                    first_blocks.push(format!("{} from {}", clock(duration), range(first)));
                }
            }
        }
        if intro || role == "hook" {
            intros.extend(block);
            last = None;
            continue;
        }
        for clip in block {
            if let Some(before) = last {
                let at = clip.number_or_zero("startMs");
                let previous = before.number_or_zero("startMs");
                if at + 2_000.0 < previous && part_at(parts, previous) == part_at(parts, at) {
                    back.push(format!("{} after {}", range(clip), range(before)));
                }
            }
            last = Some(clip);
            body.push(clip);
        }
    }
    let mut flags = Vec::new();
    let (mut paused, mut filler, mut long) = (Vec::new(), Vec::new(), Vec::new());
    for &clip in &intros {
        let (from, to) = (clip.number_or_zero("startMs"), clip.number_or_zero("endMs"));
        let mut previous = None;
        let mut longest = 0.0_f64;
        let mut spoken = 0;
        for word in times
            .indexes(|a, _| a < from, |_, b| b <= to)
            .filter_map(|i| words.get(i))
        {
            if let Some(end) = previous {
                longest = longest.max(word.number_or_zero("startMs") - end);
            }
            previous = Some(word.number_or_zero("endMs"));
            if spoken < 2 {
                let lower = word.text("text").to_lowercase();
                let text = lower.trim_matches(|c: char| !(c.is_alphanumeric() || c == '\''));
                if !text.is_empty() && !FILLER.contains(&text) {
                    spoken += 1;
                }
            }
        }
        if longest > TEASER_PAUSE_MS {
            paused.push(format!("{} ({:.1} s)", range(clip), longest / 1000.0));
        }
        if spoken < 2 {
            filler.push(range(clip));
        }
        if length(clip) > INTRO_CLIP_MS {
            long.push(range(clip));
        }
    }
    if !paused.is_empty() {
        flags.push(format!("{} intro clips hold a pause over {:.1} s: {}. The team: \"Dead space like this must be removed.\" Cut each at its pause, or choose a tighter moment.", paused.len(), TEASER_PAUSE_MS / 1000.0, paused.iter().take(4).join_text(", ")));
    }
    let opening: f64 = opening.iter().map(length).sum();
    if opening > OPENING_MS {
        flags.push(format!("The opening's clips run {} before the first cut-in. Keep it under {} s: the few strongest moments, each short.", clock(opening), OPENING_MS / 1000.0));
    }
    flags.extend(edit_formats::list_note!(long_intros, "; ", "A case's intro clips run long ({}): two to five clips of 1-8 seconds each, the moments the transition promises."));
    if !back.is_empty() {
        flags.push(format!("A case's footage goes back to a moment it already passed: {}. The team: \"It seems like there is some switching up in the footage that shouldn't be there.\" Play each case's footage in its own order; only the intro clips come from later.", back.iter().take(3).join_text("; ")));
    }
    let mid: Vec<String> = clips
        .iter()
        .filter(|clip| store::is_cut_in(clip))
        .enumerate()
        .filter_map(|(index, clip)| {
            let purpose = roles.get(index).copied().unwrap_or("");
            if purpose != "transition" && purpose != "case-opening" {
                return None;
            }
            let text = clip.text("narration").trim();
            if text.is_empty() {
                return None;
            }
            let first_word = text
                .split(|char: char| !char.is_alphanumeric())
                .next()
                .unwrap_or("")
                .to_lowercase();
            let second = text.split_whitespace().nth(1).map(|word| {
                word.trim_matches(|char: char| !char.is_alphanumeric())
                    .to_lowercase()
            });
            (MID.contains(&first_word.as_str()) && second.as_deref() != Some("case")).then(|| {
                format!(
                    "a {} opening \"{}\"",
                    purpose.replace('-', " "),
                    text.chars().take(50).collect::<String>()
                )
            })
        })
        .collect();
    if !mid.is_empty() {
        flags.push(format!("{} starts mid-thought ({}). The team: \"It seems like we start in the middle of something.\" Open it so it stands on its own: who, what, where.", if mid.len() == 1 { "A cut-in".to_owned() } else { format!("{} cut-ins", mid.len()) }, mid.join("; ")));
    }
    let reused = |clip: &Value| {
        parts
            .get(part_at(parts, clip.number_or_zero("startMs")))
            .is_some_and(|part| part.get("reuse").is_some())
    };
    flags.extend(edit_formats::list_note!(
        long,
        ", ",
        "Intro clips over 8 s: {}. Each intro clip is one strong moment of 1 to 8 seconds."
    ));
    flags.extend(edit_formats::list_note!(filler, ", ", "Intro clips with no line in them: {}. An intro clip says something that lands, never a stammer or a stretch with no words."));
    let unplayed = unplayed(
        intros.into_iter().filter(|clip| !reused(clip)),
        body.into_iter(),
    );
    flags.extend(edit_formats::list_note!(unplayed, ", ", "Intro clips that never play in the body: {}. Every intro clip is a promise: its moment plays again in that case's body, where it happens."));
    flags.extend(edit_formats::list_note!(first_blocks, "; ", "A case's first block runs long ({}). After the case opening, the first block runs one to two minutes, then a cut-in."));
    let empty: Vec<String> = clips
        .iter()
        .filter(|clip| !store::is_cut_in(clip) && length(clip) < 500.0)
        .map(range)
        .collect();
    flags.extend(edit_formats::list_note!(
        empty,
        ", ",
        "Clips under half a second: {}. Take them out."
    ));
    flags.extend(text_flags(script, clips, &roles, true));
    flags
}

/// What the team would flag on a footage script as it's saved.
pub fn audit(script: &Value) -> Vec<String> {
    let format = format_of(script);
    if format.taught {
        return Vec::new();
    }
    let clips = store::clips(script);
    let pace = if format.kind == "courtroom" {
        Vec::new()
    } else {
        pace_flags(script, clips, !format.compilation)
    };
    if !format.compilation && format.kind != "courtroom" {
        let mut flags = text_flags(script, clips, &purposes(clips, &format, false), false);
        flags.extend(pace);
        return flags;
    }
    let mut flags = team_flags(script, &format, clips);
    flags.extend(pace);
    flags
}

// ---------------------------------------------------------------- pages

const WIDTH: f64 = 624.0;
const HEIGHT: f64 = 864.0;
const TEXT: f64 = 16.0;
const LINE: f64 = 18.4;
const HEADING: f64 = 19.0 * 96.0 / 72.0;
const RANGE_GAP: f64 = 4.8;

struct Face {
    widths: HashMap<char, f64>,
    pairs: HashMap<(char, char), f64>,
}

static FACES: LazyLock<(Face, Face)> = LazyLock::new(|| {
    let all: Value = serde_json::from_str(include_str!("arial.json")).unwrap_or(Value::Null);
    let face = |name: &str| {
        let metrics = |field: &str| {
            all.get(name)
                .and_then(|face| face.object(field))
                .into_iter()
                .flatten()
                .map(|(key, value)| (key.chars(), value.as_f64().unwrap_or(0.0)))
        };
        Face {
            widths: metrics("widths")
                .filter_map(|(mut key, width)| Some((key.next()?, width)))
                .collect(),
            pairs: metrics("pairs")
                .filter_map(|(mut key, width)| Some(((key.next()?, key.next()?), width)))
                .collect(),
        }
    };
    (face("regular"), face("bold"))
});

/// Arial's advance widths and kerning pairs, as Repack measured them in Chrome.
/// Carry the last glyph across word boundaries so a wrap needs no temporary strings.
#[derive(Clone, Copy, Default)]
struct Line {
    units: f64,
    last: Option<char>,
}
impl Line {
    fn add(mut self, face: &Face, ch: char) -> Self {
        self.units += face
            .widths
            .get(&ch)
            .or_else(|| face.widths.get(&'0'))
            .copied()
            .unwrap_or(556.0);
        if let Some(last) = self.last {
            self.units += face.pairs.get(&(last, ch)).copied().unwrap_or(0.0);
        }
        self.last = Some(ch);
        self
    }
    fn width(self, px: f64) -> f64 {
        self.units * px / 1000.0
    }
}

fn text_width(text: &str, px: f64, bold: bool) -> f64 {
    let face = if bold { &FACES.1 } else { &FACES.0 };
    text.chars()
        .fold(Line::default(), |line, c| line.add(face, c))
        .width(px)
}

/// Wrap at spaces. Only split a word if it cannot fit on an empty line.
fn line_count(text: &str, px: f64, bold: bool) -> usize {
    let face = if bold { &FACES.1 } else { &FACES.0 };
    let mut lines = 0;
    for paragraph in text.split('\n') {
        lines += 1;
        let mut line = Line::default();
        for word in paragraph.split(' ') {
            let mut next = if line.last.is_some() {
                line.add(face, ' ')
            } else {
                line
            };
            for ch in word.chars() {
                next = next.add(face, ch);
            }
            if next.width(px) <= WIDTH {
                line = next;
                continue;
            }
            if line.last.is_some() {
                lines += 1;
            }
            line = Line::default();
            for ch in word.chars() {
                let next = line.add(face, ch);
                if next.width(px) > WIDTH {
                    lines += 1;
                    line = Line::default().add(face, ch);
                } else {
                    line = next;
                }
            }
        }
    }
    lines
}

/// The script's title line, as its Doc heads it.
pub fn heading(script: &Value) -> String {
    let own = script.text("heading").trim();
    if !own.is_empty() {
        return own.to_owned();
    }
    let series = if script.text("channel").is_empty() {
        match script.text("kind") {
            "foia" => "FOIA ",
            "courtroom" => "COURT ",
            _ => "INTERRO ",
        }
    } else {
        ""
    };
    let suspects: Vec<String> = script.strings("suspects");
    let title = script.text("title");
    if script.get("compilation") == Some(&json!(true)) || suspects.is_empty() {
        format!("{series}{title}")
    } else {
        format!("{series}{} - {title}", suspects.join(" & "))
    }
}

fn asset_count(script: &Value) -> usize {
    let link = |url: &str| {
        (url.starts_with("http://") || url.starts_with("https://"))
            && !url.chars().any(char::is_whitespace)
    };
    let parts = store::parts(script);
    let urls: Vec<&str> = parts
        .iter()
        .filter(|part| part.get("reuse").is_none())
        .map(|part| part.text("url"))
        .filter(|url| link(url))
        .collect();
    if script.get("compilation") == Some(&json!(true)) {
        return urls.len();
    }
    if script.text("sourceKind") == "compilation" && parts.len() > 1 {
        let mut unique = urls;
        unique.sort_unstable();
        unique.dedup();
        return unique.len();
    }
    usize::from(link(script.text("sourceUrl")))
}

fn clip_range(clip: &Value, script: &Value) -> String {
    super::blocks::range(
        clip.number_or_zero("startMs"),
        clip.number_or_zero("endMs"),
        store::parts(script),
    )
}

/// How many Letter pages the script runs, as its Doc lays it out.
pub fn page_count(script: &Value) -> u64 {
    pages_for(script, store::clips(script))
}

/// Measure a proposed layout against the same heading and sources, without copying the transcript.
pub(super) fn pages_for(script: &Value, clips: &[Value]) -> u64 {
    let assets = asset_count(script) as f64;
    let mut used = line_count(&heading(script), HEADING, true) as f64 * HEADING * 1.15
        + 32.0
        + if assets > 0.0 { LINE + 6.0 } else { 0.0 }
        + assets * LINE
        + (16.0 + LINE);
    let mut gap = 32.0;
    let mut page = 0;
    let mut place = |taken: f64, height: f64, keep: f64| {
        let top = used + taken;
        if top > 1.0 && top + height + keep > HEIGHT + 1.0 {
            page += 1;
            used = height;
        } else {
            used = top + height;
        }
    };
    let hidden = !when_style(script.text("title"));
    let compilation = script.get("compilation") == Some(&json!(true));
    let courtroom = courtroom_now(script);
    let running = courtroom && !compilation;
    let mut seen_start = false;
    let plus = text_width("+", TEXT, false);
    let left = text_width("(", TEXT, false);
    let right = text_width(")", TEXT, false);
    for (index, block) in clips.split_inclusive(store::is_cut_in).enumerate() {
        let (own, cue) = match block.split_last() {
            Some((cue, own)) if store::is_cut_in(cue) => (own, Some(cue)),
            _ => (block, None),
        };
        let start = compilation && (own.is_empty() || (index == 0 && hidden));
        let divider = start && seen_start;
        seen_start |= start;
        if !own.is_empty() {
            let (mut rows, mut row) = (1.0, 0.0);
            let mut put = |piece: f64| {
                if row > 0.0 && row + RANGE_GAP + piece > WIDTH {
                    rows += 1.0;
                    row = piece;
                } else {
                    row += if row > 0.0 { RANGE_GAP } else { 0.0 } + piece;
                }
            };
            for (at, clip) in own.iter().enumerate() {
                if at > 0 {
                    put(plus);
                }
                put(left + text_width(&clip_range(clip, script), TEXT, false) + right);
            }
            if divider {
                place(gap, LINE, 16.0 + rows * LINE);
                gap = 16.0;
            }
            place(gap, rows * LINE, 0.0);
            gap = if running {
                if cue.is_some() && index == 0 {
                    16.0
                } else {
                    0.0
                }
            } else if cue.is_some() {
                16.0
            } else {
                32.0
            };
        }
        if let Some(cue) = cue {
            let height = line_count(cue.text("narration"), TEXT, false) as f64 * LINE;
            if divider && own.is_empty() {
                place(gap, LINE, 16.0 + height);
                gap = 16.0;
            }
            place(gap, height, 0.0);
            gap = if running { 0.0 } else { 32.0 };
        }
    }
    if courtroom {
        place(32.0, LINE, 0.0);
    }
    page + 1
}

/// The editor's mute notes, put on by the app (house.ts `withMuteNotes`): each footage clip saying a word that's muted
/// ("sex", "rape"…) gets an `edit:` note naming the words and when, unless a note there already asks to mute them. How
/// many clips got one.
pub fn with_mute_notes(script: &mut Value) -> usize {
    static MUTED: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let Some(muted) = MUTED
        .get_or_init(|| {
            regex::Regex::new(
                r"(?i)\b(sex|sexual|sexually|rape|raped|raping|penis|vagina|molest\w*|porn\w*)\b",
            )
            .ok()
        })
        .as_ref()
    else {
        return 0;
    };
    let said: Vec<(f64, String)> = store::words(script)
        .iter()
        .filter(|word| muted.is_match(word.text("text")))
        .map(|word| (word.number_or_zero("startMs"), word.text("text").to_owned()))
        .collect();
    let Some(clips) = script.get_mut("clips").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut added = 0;
    for clip in clips.iter_mut().filter(|clip| !store::is_cut_in(clip)) {
        let (start, end) = (clip.number_or_zero("startMs"), clip.number_or_zero("endMs"));
        let words: Vec<&(f64, String)> = said
            .iter()
            .filter(|(at, _)| *at >= start - 50.0 && *at < end)
            .collect();
        let mut notes = clip.items("notes").to_vec();
        let asked = notes.iter().any(|note| {
            note.text("text")
                .to_lowercase()
                .split(|char: char| !char.is_alphanumeric() && char != '_')
                .any(|word| word == "mute")
        });
        if words.is_empty() || asked {
            continue;
        }
        let mut named: Vec<String> = Vec::new();
        for (_, word) in &words {
            let bare: String = word
                .chars()
                .filter(|char| char.is_alphabetic() || *char == '\'')
                .collect();
            let bare = format!("\"{}\"", bare.to_lowercase());
            crate::push_unique(&mut named, bare);
        }
        let times: Vec<String> = words
            .iter()
            .map(|(at, _)| super::blocks::stamp(*at))
            .collect();
        let text = format!("edit: mute {} ({}).", named.join(", "), times.join(", "));
        notes.push(json!({ "id": crate::ids::uuid(), "text": text, "at": crate::files::now_ms() }));
        store::object(clip).insert("notes".to_owned(), json!(notes));
        added += 1;
    }
    added
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn replay_uses_the_union_and_preserves_halfway_rounding_on_fractional_cuts() {
        let clip = |start: f64, end: f64| json!({"startMs":start,"endMs":end});
        let opening = clip(100., 200.);
        let repeated = [
            clip(123., 149.),
            clip(123., 140.),
            clip(0., 123.),
            clip(147., 149.),
        ];
        assert!(!replayed_by(repeated.iter())(&opening));
        assert!(replayed_by(repeated.iter().chain([&clip(180., 181.)]))(
            &opening
        ));
        let from = 126.33333333333333;
        let crossing = 742.5378333333334;
        let end = 1131.3796666666667;
        let body = [
            clip(from, end),
            clip(crossing, end),
            clip(crossing, 1418.1666666666665),
        ];
        assert!(!replayed_by(body.iter())(&clip(from, 2710.)));
    }

    #[test]
    fn pages_keep_kerning_long_words_and_blank_paragraphs() {
        assert_eq!(text_width("AV", 1000., false), 1260.);
        assert_eq!(line_count(&"W".repeat(82), TEXT, false), 2);
        assert_eq!(line_count(&"W".repeat(83), TEXT, false), 3);
        assert_eq!(line_count("  café   🐾\n\n下一行", TEXT, false), 3);
        let mut script = json!({"compilation":true,"clips":[]});
        let clips = vec![json!({"kind":"cut-in","narration":"A line on its own."}); 40];
        let pages = pages_for(&script, &clips);
        assert!(pages > page_count(&script));
        store::object(&mut script).insert("clips".into(), json!(clips));
        assert_eq!(page_count(&script), pages);
    }

    #[test]
    fn a_channels_script_has_no_flags_and_a_page_count() {
        let script = json!({"title": "Case", "channel": "v2", "clips": [{"id": "a", "kind": "cut-in", "narration": "To understand how this happened, let's go back."}]});
        assert!(audit(&script).is_empty());
        assert_eq!(page_count(&script), 1);
    }

    #[test]
    fn transitions_start_a_new_case_and_notes_stay_in_review_order() {
        let script = json!({"suspects":["Maria Santos"]});
        let line = |text: &str| json!({"kind":"cut-in","narration":text});
        let clips = [
            line("Maria Santos called."),
            json!({"kind":"footage"}),
            line("Then, another case."),
            line("To understand why, watch the door."),
            line("Maria left."),
            line("Then, another case."),
            line("In the end, Maria returned."),
        ];
        let roles = [
            "intro",
            "transition",
            "case-opening",
            "cut-in",
            "transition",
            "outro",
        ];
        let notes = text_flags(&script, &clips, &roles, true);
        let expected = [
            "Narration about the telling",
            "Transitions open the same way",
            "Case openings without a date",
            "People first named without their full name: Maria Santos",
            "People first named in an outro: Maria Santos",
        ];
        assert_eq!(notes.len(), expected.len(), "{notes:?}");
        for (note, start) in notes.iter().zip(expected) {
            assert!(note.starts_with(start), "{note}");
        }
        assert!(text_flags(&script, &clips, &roles[..2], true).is_empty());
    }

    #[test]
    fn a_house_script_is_flagged_as_the_team_would() {
        let script = json!({
            "title": "Case",
            "kind": "interrogation",
            "clips": [
                {"id": "a", "startMs": 0, "endMs": 10_000},
                {"id": "b", "kind": "cut-in", "narration": "To understand how this happened, it helps to go back to 123 Main Street."},
                {"id": "c", "startMs": 10_000, "endMs": 20_000},
                {"id": "d", "kind": "cut-in", "narration": "In the end, he was sentenced."},
            ],
        });
        let flags = audit(&script);
        assert!(
            flags
                .iter()
                .any(|flag| flag.starts_with("Narration about the telling")),
            "{flags:?}"
        );
        let long = "word ".repeat(1_000);
        let longer =
            json!({"title": "Case", "clips": [{"id": "x", "kind": "cut-in", "narration": long}]});
        assert!(page_count(&longer) >= 2);
        assert!(text_width("abc", 16.0, false) > 0.0);
    }
}
