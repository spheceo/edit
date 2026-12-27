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
use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::{json, Value};

use super::blocks::stamp as clock;
use super::store;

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
const NOT_PEOPLE: [&str; 21] = [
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
];
const NOT_PEOPLE_MORE: [&str; 1] = ["attorney"];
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
    NOT_PEOPLE.contains(&word) || NOT_PEOPLE_MORE.contains(&word)
}

/// The words of a text, bare of punctuation at their ends (apostrophes kept).
fn words_of(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| {
            word.trim_matches(|char: char| !(char.is_alphanumeric() || char == '\''))
                .to_owned()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

fn lower(words: &[String]) -> Vec<String> {
    words.iter().map(|word| word.to_lowercase()).collect()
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

fn get<T: Clone>(list: &[T], at: usize) -> Option<T> {
    list.get(at).cloned()
}

/// An address, a room or a named school, hotel or business in a cut-in.
fn places(text: &str) -> Vec<String> {
    let said = words_of(text);
    let low = lower(&said);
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

/// A care word within two words of a child.
fn child_pairs(text: &str) -> Vec<String> {
    let low = lower(&words_of(text));
    let mut found = Vec::new();
    for (index, word) in low.iter().enumerate() {
        if !YOUNG.contains(&word.as_str()) {
            continue;
        }
        let near = low
            .get(index.saturating_sub(3)..(index + 3).min(low.len()))
            .unwrap_or_default();
        if near.iter().any(|one| CARE.contains(&one.as_str())) {
            found.push(near.join(" "));
        }
    }
    found
}

fn care_words(text: &str) -> usize {
    lower(&words_of(text))
        .iter()
        .filter(|word| CARE.contains(&word.as_str()))
        .count()
}

/// Harm told by the blow: "hit in the head", "punched her".
fn blows(text: &str) -> Vec<String> {
    let low = lower(&words_of(text));
    let mut found = Vec::new();
    for (index, word) in low.iter().enumerate() {
        let next = low.get(index + 1).map_or("", String::as_str);
        let hit = ["hit", "hitting", "struck", "beating", "beat"].contains(&word.as_str())
            && ["in", "her", "him", "them", "the", "his", "their"].contains(&next);
        if hit || BLOWS.contains(&word.as_str()) {
            found.push(
                low.get(index..(index + 3).min(low.len()))
                    .unwrap_or_default()
                    .join(" "),
            );
        }
    }
    found
}

fn has_date(text: &str) -> bool {
    lower(&words_of(text)).iter().any(|word| {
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
    given.extend(
        script
            .array("suspects")
            .map(|all| {
                all.iter()
                    .filter_map(|one| one.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    let mut out: Vec<Vec<String>> = Vec::new();
    for one in given {
        let name = one.split('(').next().unwrap_or("").trim().to_owned();
        let parts: Vec<String> = name.split_whitespace().map(str::to_owned).collect();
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
        if !out.iter().any(|kept| kept.join(" ") == parts.join(" ")) {
            out.push(parts);
        }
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

pub(crate) fn part_at(parts: &[Value], ms: f64) -> usize {
    parts
        .iter()
        .position(|part| ms < part.number_or_zero("startMs") + part.number_or_zero("durationMs"))
        .unwrap_or(parts.len().saturating_sub(1))
}

pub(crate) fn replayed_ms(clip: &Value, later: &[&Value]) -> f64 {
    let (from, to) = (clip.number_or_zero("startMs"), clip.number_or_zero("endMs"));
    let mut spans: Vec<(f64, f64)> = later
        .iter()
        .map(|other| {
            (
                other.number_or_zero("startMs").max(from),
                other.number_or_zero("endMs").min(to),
            )
        })
        .filter(|(start, end)| end > start)
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let (mut total, mut reached) = (0.0, from);
    for (start, end) in spans {
        total += (end - start.max(reached)).max(0.0);
        reached = reached.max(end);
    }
    total
}

/// script mode's house rules on the narration.
pub(crate) fn text_flags(
    script: &Value,
    clips: &[Value],
    roles: &[&str],
    compilation: bool,
) -> Vec<String> {
    let cut_ins: Vec<(String, &str)> = clips
        .iter()
        .filter(|clip| store::is_cut_in(clip))
        .take(roles.len())
        .enumerate()
        .map(|(at, clip)| {
            (
                clip.text("narration").trim().to_owned(),
                roles.get(at).copied().unwrap_or(""),
            )
        })
        .collect();
    let outro = |purpose: &str| purpose == "outro" || purpose == "conclusion";
    let mut flags = Vec::new();
    let long_outros: Vec<String> = cut_ins
        .iter()
        .filter(|(text, purpose)| outro(purpose) && words_of(text).len() > OUTRO_WORDS)
        .map(|(text, _)| format!("{} words, {}", words_of(text).len(), quote(text)))
        .collect();
    if !long_outros.is_empty() {
        let n = long_outros.len();
        flags.push(format!("{n} outro{} run{} over {OUTRO_WORDS} words ({}). An outro is the outcome in one or two sentences: who was arrested, charged, convicted or sentenced, without every date, count and the judge, and nothing that came after.", plural(n, "", "s"), plural(n, "s", ""), long_outros.join("; ")));
    }
    if compilation {
        let bare: Vec<String> = cut_ins
            .iter()
            .filter(|(text, purpose)| {
                outro(purpose) && !text.is_empty() && !text.to_lowercase().contains("in the end")
            })
            .map(|(text, _)| quote(text))
            .collect();
        if !bare.is_empty() {
            flags.push(format!("Outros that don't open \"In the end, …\": {}. Each case's outro gives its outcome, opening \"In the end, …\".", bare.join("; ")));
        }
    }
    let judged: Vec<String> = cut_ins
        .iter()
        .filter(|(text, purpose)| {
            outro(purpose) && (text.contains("concluded that") || text.contains("determined that"))
        })
        .map(|(text, _)| quote(text))
        .collect();
    if !judged.is_empty() {
        flags.push(format!("An outro states a conclusion of guilt ({}). Keep allegations, charges and outcomes distinct: \"he was charged with…\", \"a jury found him guilty of…\".", judged.join("; ")));
    }
    let exempt = [
        "intro",
        "hook",
        "title-line",
        "transition",
        "reuse-link",
        "intro-and-case-opening",
    ];
    let long: Vec<String> = cut_ins
        .iter()
        .enumerate()
        .filter(|(index, (text, purpose))| {
            !(outro(purpose) || exempt.contains(purpose) || (!compilation && *index == 0))
                && words_of(text).len() > CUT_IN_WORDS
        })
        .map(|(_, (text, purpose))| {
            format!(
                "a {} of {} words, {}",
                purpose.replace('-', " "),
                words_of(text).len(),
                quote(text)
            )
        })
        .collect();
    if !long.is_empty() {
        flags.push(format!("Cut-ins over {CUT_IN_WORDS} words ({}). A cut-in runs 50 to 65 words: what the viewer needs and the footage can't say, never a retelling of what it just showed.", long.join("; ")));
    }
    let named: Vec<String> = cut_ins.iter().flat_map(|(text, _)| places(text)).collect();
    if !named.is_empty() {
        flags.push(format!("Addresses or named places the story doesn't turn on: {}. Give the city, state and agency; leave out streets, room numbers, schools and businesses unless the story turns on them.", named.join(", ")));
    }
    let pairs: Vec<String> = cut_ins
        .iter()
        .flat_map(|(text, _)| child_pairs(text))
        .collect();
    if !pairs.is_empty() {
        flags.push(format!("A care word beside \"child\" ({}). Never pair them: write \"images of a child\" or name the charge once in plain terms.", pairs.iter().map(|pair| format!("\"{pair}\"")).collect::<Vec<_>>().join(", ")));
    }
    let heavy: Vec<String> = cut_ins
        .iter()
        .filter(|(text, _)| care_words(text) >= 3)
        .map(|(text, _)| format!("{} in {}", care_words(text), quote(text)))
        .collect();
    if !heavy.is_empty() {
        flags.push(format!("Care words beyond what the story needs ({}). Use sexual, rape, abuse and the like once to make the charge clear, never in a list of every count.", heavy.join("; ")));
    }
    let struck: Vec<String> = cut_ins.iter().flat_map(|(text, _)| blows(text)).collect();
    if !struck.is_empty() {
        flags.push(format!("Harm told by the blow ({}). Say what it meant (\"the baby had been hurt\"), never the blow itself.", struck.iter().map(|blow| format!("\"{blow}\"")).collect::<Vec<_>>().join(", ")));
    }
    let telling: Vec<String> = cut_ins
        .iter()
        .filter(|(text, _)| {
            TELLING
                .iter()
                .any(|phrase| text.to_lowercase().contains(phrase))
        })
        .map(|(text, _)| quote(text))
        .collect();
    if !telling.is_empty() {
        flags.push(format!("Narration about the telling ({}). Tell the story forward; when the footage jumps back, give the time and move on (\"Earlier that afternoon, …\").", telling.join("; ")));
    }
    if compilation {
        let mut seen: Vec<String> = Vec::new();
        let mut twice: Vec<String> = Vec::new();
        for (text, purpose) in &cut_ins {
            if *purpose != "transition" || text.is_empty() {
                continue;
            }
            let opening = lower(&words_of(text))
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            if seen.contains(&opening) && !twice.contains(&opening) {
                twice.push(opening.clone());
            }
            seen.push(opening);
        }
        if !twice.is_empty() {
            flags.push(format!(
                "Transitions open the same way: {}. Vary how each transition opens.",
                twice
                    .iter()
                    .map(|one| format!("\"{one}…\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let undated: Vec<String> = cut_ins
            .iter()
            .filter(|(text, purpose)| *purpose == "case-opening" && !has_date(text))
            .map(|(text, _)| quote(text))
            .collect();
        if !undated.is_empty() {
            flags.push(format!("Case openings without a date ({}). Open on the verified date (\"On May 29, 2024, …\"); when no source gives one, say so in the report.", undated.join("; ")));
        }
    }
    let mut cases: Vec<Vec<&(String, &str)>> = vec![Vec::new()];
    for one in &cut_ins {
        if one.1 == "transition" {
            cases.push(Vec::new());
        }
        if let Some(last) = cases.last_mut() {
            last.push(one);
        }
    }
    let known = people(script);
    let mut short_names: Vec<String> = Vec::new();
    let mut late_names: Vec<String> = Vec::new();
    for own in &cases {
        for person in &known {
            let full = person.join(" ");
            let (Some(first_name), Some(surname)) = (person.first(), person.last()) else {
                continue;
            };
            let first = own.iter().find(|(text, _)| {
                words_of(text).iter().any(|word| {
                    word == first_name || word.strip_suffix("'s") == Some(first_name.as_str())
                })
            });
            let Some((text, purpose)) = first else {
                continue;
            };
            let said = words_of(text);
            let stem: String = surname.chars().take(4).collect();
            let introduced = text.contains(&full)
                || said.iter().enumerate().any(|(at, word)| {
                    said.get(at + 1).is_some_and(|next| {
                        capital(next)
                            && (word.starts_with(first_name.as_str())
                                || (surname.chars().count() >= 4 && next.starts_with(&stem)))
                            && capital(word)
                    })
                });
            if outro(purpose) {
                late_names.push(full);
            } else if !introduced {
                short_names.push(full);
            }
        }
        for (text, _) in own.iter().filter(|(_, purpose)| outro(purpose)) {
            let said = words_of(text);
            let mut at = 0;
            while at < said.len() {
                let mut run = 0;
                while said
                    .get(at + run)
                    .is_some_and(|word| capital(word) && !not_people(&word.to_lowercase()))
                {
                    run += 1;
                }
                if run >= 2 {
                    let mut name: Vec<String> = said.get(at..at + run).unwrap_or_default().to_vec();
                    while name.first().is_some_and(|word| {
                        MONTHS.contains(&word.to_lowercase().as_str())
                            || NAME_OPENERS.contains(&word.as_str())
                    }) {
                        name.remove(0);
                    }
                    let earlier =
                        own.iter()
                            .filter(|(_, purpose)| !outro(purpose))
                            .any(|(other, _)| {
                                words_of(other).iter().any(|word| {
                                    name.iter()
                                        .any(|part| part.chars().count() > 2 && part == word)
                                })
                            });
                    let full = name.join(" ");
                    if name.len() >= 2 && !earlier && !late_names.contains(&full) {
                        late_names.push(full);
                    }
                }
                at += run.max(1);
            }
        }
    }
    if !short_names.is_empty() {
        flags.push(format!("People first named without their full name: {}. Introduce each person by full name, and age when the evidence gives it, the first time they matter.", short_names.join(", ")));
    }
    if !late_names.is_empty() {
        flags.push(format!("People first named in an outro: {}. Introduce them where they first matter in the case; an outro only uses names the viewer knows.", late_names.join(", ")));
    }
    flags
}

fn said_in(script: &Value, clip: &Value) -> Vec<String> {
    let (from, to) = (clip.number_or_zero("startMs"), clip.number_or_zero("endMs"));
    store::words(script)
        .iter()
        .filter(|word| {
            word.number_or_zero("startMs") >= from - 50.0 && word.number_or_zero("startMs") < to
        })
        .map(|word| word.text("text").to_owned())
        .collect()
}

/// The opening and the pacing, as the producers revised them.
pub(crate) fn pace_flags(script: &Value, clips: &[Value], single: bool) -> Vec<String> {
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
        flags.push(format!("The video opens on a sound-only recording ({}). The first clip is the title's moment with picture: the person confronted with what the title promises; a sound-only clip can come later in the intro, with an edit note saying what it is.", quote(&said_in(script, first).join(" "))));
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
        if !short.is_empty() {
            flags.push(format!("Cut-ins after too little footage ({}). A cut-in needs a block worth breaking, about a minute or more: join it to the next, or move the cut-in.", short.join("; ")));
        }
    }
    let crumbs: Vec<String> = footage
        .iter()
        .filter(|clip| {
            let said: Vec<String> = said_in(script, clip)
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
        .map(|clip| quote(&said_in(script, clip).join(" ")))
        .collect();
    if !crumbs.is_empty() {
        flags.push(format!("Crumbs: clips of only {}. Take them out, or play the stretch around them as one range.", crumbs.join(", ")));
    }
    static CHILD: LazyLock<Option<regex::Regex>> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\bchild(?:ren)?\b").ok());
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
    #[derive(Clone, Copy, PartialEq)]
    enum Role {
        Opening,
        CaseIntro,
        Body,
    }
    let mut kinds: Vec<Role> = Vec::new();
    let (mut cue, mut role) = (0, Role::Opening);
    for clip in clips {
        if store::is_cut_in(clip) {
            let purpose = roles.get(cue).copied().unwrap_or("");
            role = match purpose {
                "transition" => Role::CaseIntro,
                "hook" if role == Role::Opening => Role::Opening,
                "intro" => Role::CaseIntro,
                _ => Role::Body,
            };
            cue += 1;
        }
        kinds.push(role);
    }
    let kind_at = |at: usize| kinds.get(at).copied().unwrap_or(Role::Body);
    let range = |clip: &Value| {
        format!(
            "({}-{})",
            clock(clip.number_or_zero("startMs")),
            clock(clip.number_or_zero("endMs"))
        )
    };
    let length =
        |clip: &Value| (clip.number_or_zero("endMs") - clip.number_or_zero("startMs")).max(0.0);
    let words_in = |clip: &Value| -> Vec<&Value> {
        store::words(script)
            .iter()
            .filter(|word| {
                word.number_or_zero("startMs") >= clip.number_or_zero("startMs")
                    && word.number_or_zero("endMs") <= clip.number_or_zero("endMs")
            })
            .collect()
    };
    let parts = store::parts(script);
    let mut flags = Vec::new();
    let paused: Vec<String> = clips
        .iter()
        .enumerate()
        .filter(|(at, clip)| !store::is_cut_in(clip) && kind_at(*at) != Role::Body)
        .filter_map(|(_, clip)| {
            let inside = words_in(clip);
            let longest = inside
                .windows(2)
                .map(|pair| match pair {
                    [a, b] => b.number_or_zero("startMs") - a.number_or_zero("endMs"),
                    _ => 0.0,
                })
                .fold(0.0, f64::max);
            (longest > TEASER_PAUSE_MS)
                .then(|| format!("{} ({:.1} s)", range(clip), longest / 1000.0))
        })
        .collect();
    if !paused.is_empty() {
        flags.push(format!("{} intro clips hold a pause over {:.1} s: {}. The team: \"Dead space like this must be removed.\" Cut each at its pause, or choose a tighter moment.", paused.len(), TEASER_PAUSE_MS / 1000.0, paused.iter().take(4).cloned().collect::<Vec<_>>().join(", ")));
    }
    let opening: f64 = clips
        .iter()
        .take_while(|clip| !store::is_cut_in(clip))
        .map(length)
        .sum();
    if opening > OPENING_MS {
        flags.push(format!("The opening's clips run {} before the first cut-in. Keep it under {} s: the few strongest moments, each short.", clock(opening), OPENING_MS / 1000.0));
    }
    let mut long_intros: Vec<String> = Vec::new();
    let (mut run, mut first): (f64, Option<&Value>) = (0.0, None);
    for (at, clip) in clips.iter().enumerate() {
        if kind_at(at) == Role::CaseIntro && !store::is_cut_in(clip) {
            first = first.or(Some(clip));
            run += length(clip);
        } else if store::is_cut_in(clip) {
            if run > CASE_INTRO_MS {
                long_intros.push(format!(
                    "{} from {} on",
                    clock(run),
                    first.map(range).unwrap_or_default()
                ));
            }
            run = 0.0;
            first = None;
        }
    }
    if !long_intros.is_empty() {
        flags.push(format!("A case's intro clips run long ({}): two to five clips of 1-8 seconds each, the moments the transition promises.", long_intros.join("; ")));
    }
    let mut back: Vec<String> = Vec::new();
    let mut last: Option<&Value> = None;
    for (at, clip) in clips.iter().enumerate() {
        if store::is_cut_in(clip) {
            if kind_at(at) != Role::Body {
                last = None;
            }
            continue;
        }
        if kind_at(at) != Role::Body {
            continue;
        }
        if let Some(before) = last {
            if part_at(parts, before.number_or_zero("startMs"))
                == part_at(parts, clip.number_or_zero("startMs"))
                && clip.number_or_zero("startMs") + 2_000.0 < before.number_or_zero("startMs")
            {
                back.push(format!("{} after {}", range(clip), range(before)));
            }
        }
        last = Some(clip);
    }
    if !back.is_empty() {
        flags.push(format!("A case's footage goes back to a moment it already passed: {}. The team: \"It seems like there is some switching up in the footage that shouldn't be there.\" Play each case's footage in its own order; only the intro clips come from later.", back.iter().take(3).cloned().collect::<Vec<_>>().join("; ")));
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
    let intros: Vec<&Value> = clips
        .iter()
        .enumerate()
        .filter(|(at, clip)| !store::is_cut_in(clip) && kind_at(*at) != Role::Body)
        .map(|(_, clip)| clip)
        .collect();
    let long: Vec<String> = intros
        .iter()
        .filter(|clip| length(clip) > INTRO_CLIP_MS)
        .map(|clip| range(clip))
        .collect();
    if !long.is_empty() {
        flags.push(format!(
            "Intro clips over 8 s: {}. Each intro clip is one strong moment of 1 to 8 seconds.",
            long.join(", ")
        ));
    }
    let filler: Vec<String> = intros
        .iter()
        .filter(|clip| {
            words_in(clip)
                .iter()
                .map(|word| {
                    word.text("text")
                        .to_lowercase()
                        .trim_matches(|char: char| !(char.is_alphanumeric() || char == '\''))
                        .to_owned()
                })
                .filter(|word| !word.is_empty())
                .filter(|word| !FILLER.contains(&word.as_str()))
                .count()
                < 2
        })
        .map(|clip| range(clip))
        .collect();
    if !filler.is_empty() {
        flags.push(format!("Intro clips with no line in them: {}. An intro clip says something that lands, never a stammer or a stretch with no words.", filler.join(", ")));
    }
    let body: Vec<&Value> = clips
        .iter()
        .enumerate()
        .filter(|(at, clip)| !store::is_cut_in(clip) && kind_at(*at) == Role::Body)
        .map(|(_, clip)| clip)
        .collect();
    let unplayed: Vec<String> = intros
        .iter()
        .filter(|clip| !reused(clip) && replayed_ms(clip, &body) * 2.0 < length(clip))
        .map(|clip| range(clip))
        .collect();
    if !unplayed.is_empty() {
        flags.push(format!("Intro clips that never play in the body: {}. Every intro clip is a promise: its moment plays again in that case's body, where it happens.", unplayed.join(", ")));
    }
    let mut first_blocks: Vec<String> = Vec::new();
    let (mut after_opening, mut block, mut from, mut cue) = (false, 0.0, None::<&Value>, 0);
    for clip in clips {
        if store::is_cut_in(clip) {
            if after_opening && block > FIRST_BLOCK_MS {
                first_blocks.push(format!(
                    "{} from {}",
                    clock(block),
                    from.map(range).unwrap_or_default()
                ));
            }
            after_opening = roles.get(cue).copied() == Some("case-opening");
            block = 0.0;
            from = None;
            cue += 1;
        } else if after_opening {
            from = from.or(Some(clip));
            block += length(clip);
        }
    }
    if !first_blocks.is_empty() {
        flags.push(format!("A case's first block runs long ({}). After the case opening, the first block runs one to two minutes, then a cut-in.", first_blocks.join("; ")));
    }
    let empty: Vec<String> = clips
        .iter()
        .filter(|clip| !store::is_cut_in(clip) && length(clip) < 500.0)
        .map(range)
        .collect();
    if !empty.is_empty() {
        flags.push(format!(
            "Clips under half a second: {}. Take them out.",
            empty.join(", ")
        ));
    }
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
    widths: HashMap<String, f64>,
    pairs: HashMap<String, f64>,
}

static FACES: LazyLock<(Face, Face)> = LazyLock::new(|| {
    let all: Value = serde_json::from_str(include_str!("arial.json")).unwrap_or(Value::Null);
    let face = |name: &str| {
        let map = |field: &str| -> HashMap<String, f64> {
            all.get(name)
                .and_then(|face| face.get(field))
                .and_then(Value::as_object)
                .map(|found| {
                    found
                        .iter()
                        .map(|(key, value)| (key.clone(), value.as_f64().unwrap_or(0.0)))
                        .collect()
                })
                .unwrap_or_default()
        };
        Face {
            widths: map("widths"),
            pairs: map("pairs"),
        }
    };
    (face("regular"), face("bold"))
});

/// Arial's advance widths and kerning pairs, as Repack measured them in Chrome.
fn text_width(text: &str, px: f64, bold: bool) -> f64 {
    let face = if bold { &FACES.1 } else { &FACES.0 };
    let digit = face.widths.get("0").copied().unwrap_or(556.0);
    let mut total = 0.0;
    let mut previous: Option<char> = None;
    for char in text.chars() {
        total += face.widths.get(&char.to_string()).copied().unwrap_or(digit);
        if let Some(previous) = previous {
            total += face
                .pairs
                .get(&format!("{previous}{char}"))
                .copied()
                .unwrap_or(0.0);
        }
        previous = Some(char);
    }
    total * px / 1000.0
}

/// Lines a paragraph takes when wrapped at spaces, a word wider than the line broken wherever it must be.
fn line_count(text: &str, px: f64, bold: bool) -> usize {
    let mut lines = 0;
    for paragraph in text.split('\n') {
        lines += 1;
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let next = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if text_width(&next, px, bold) <= WIDTH {
                line = next;
                continue;
            }
            if !line.is_empty() {
                lines += 1;
            }
            line = word.to_owned();
            while text_width(&line, px, bold) > WIDTH {
                let chars: Vec<char> = line.chars().collect();
                let mut fit = 1;
                while fit < chars.len()
                    && text_width(&chars.iter().take(fit + 1).collect::<String>(), px, bold)
                        <= WIDTH
                {
                    fit += 1;
                }
                line = chars.iter().skip(fit).collect();
                lines += 1;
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
    let suspects: Vec<String> = script
        .array("suspects")
        .map(|all| {
            all.iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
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
        let mut unique = urls.clone();
        unique.sort_unstable();
        unique.dedup();
        return unique.len();
    }
    usize::from(link(script.text("sourceUrl")))
}

fn clip_range(clip: &Value, script: &Value) -> String {
    let parts = store::parts(script);
    let part = (parts.len() > 1)
        .then(|| get(parts, part_at(parts, clip.number_or_zero("startMs"))))
        .flatten();
    let offset = part
        .as_ref()
        .map_or(0.0, |part| part.number_or_zero("startMs"));
    let audio = part
        .as_ref()
        .is_some_and(|part| part.get("audio") == Some(&json!(true)));
    format!(
        "{}{}–{}",
        if audio { "Audio " } else { "" },
        clock((clip.number_or_zero("startMs") - offset).max(0.0)),
        clock((clip.number_or_zero("endMs") - offset).max(0.0))
    )
}

/// How many Letter pages the script runs, as its Doc lays it out.
pub fn page_count(script: &Value) -> u64 {
    let clips = store::clips(script);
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
    let mut blocks: Vec<(Vec<&Value>, Option<&Value>)> = Vec::new();
    let mut footage: Vec<&Value> = Vec::new();
    for clip in clips {
        if store::is_cut_in(clip) {
            blocks.push((std::mem::take(&mut footage), Some(clip)));
        } else {
            footage.push(clip);
        }
    }
    if !footage.is_empty() {
        blocks.push((footage, None));
    }
    let hidden = !when_style(script.text("title"));
    let starts: Vec<usize> = if script.get("compilation") == Some(&json!(true)) {
        blocks
            .iter()
            .enumerate()
            .filter(|(index, (own, _))| own.is_empty() || (*index == 0 && hidden))
            .map(|(index, _)| index)
            .collect()
    } else {
        Vec::new()
    };
    let running = courtroom_now(script) && script.get("compilation") != Some(&json!(true));
    let narration_lines = |cue: &Value| line_count(cue.text("narration"), TEXT, false) as f64;
    for (index, (own, cue)) in blocks.iter().enumerate() {
        let divider = starts
            .iter()
            .position(|start| *start == index)
            .is_some_and(|at| at > 0);
        if !own.is_empty() {
            let (mut rows, mut row) = (1.0, 0.0);
            for (at, clip) in own.iter().enumerate() {
                let mut pieces: Vec<f64> = Vec::new();
                if at > 0 {
                    pieces.push(text_width("+", TEXT, false));
                }
                pieces.push(
                    text_width("(", TEXT, false)
                        + text_width(&clip_range(clip, script), TEXT, false)
                        + text_width(")", TEXT, false),
                );
                for piece in pieces {
                    if row > 0.0 && row + RANGE_GAP + piece > WIDTH {
                        rows += 1.0;
                        row = piece;
                    } else {
                        row += if row > 0.0 { RANGE_GAP } else { 0.0 } + piece;
                    }
                }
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
            if divider && own.is_empty() {
                place(gap, LINE, 16.0 + narration_lines(cue) * LINE);
                gap = 16.0;
            }
            place(gap, narration_lines(cue) * LINE, 0.0);
            gap = if running { 0.0 } else { 32.0 };
        }
    }
    if courtroom_now(script) {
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
            if !named.contains(&bare) {
                named.push(bare);
            }
        }
        let times: Vec<String> = words
            .iter()
            .map(|(at, _)| super::blocks::stamp(*at))
            .collect();
        let text = format!("edit: mute {} ({}).", named.join(", "), times.join(", "));
        notes.push(
            json!({ "id": crate::transcribe::uuid(), "text": text, "at": crate::files::now_ms() }),
        );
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
    fn a_channels_script_has_no_flags_and_a_page_count() {
        let script = json!({"title": "Case", "channel": "v2", "clips": [{"id": "a", "kind": "cut-in", "narration": "To understand how this happened, let's go back."}]});
        assert!(audit(&script).is_empty());
        assert_eq!(page_count(&script), 1);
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
