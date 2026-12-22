//! One colour per person across the whole video (people.ts). Subtitles take their colours from each file's transcript,
//! and each transcript colours its own voices: the same person came out in three colours across files, and different
//! people in different files shared one. So after anything that places or relabels people's words (subtitles, the
//! intro's captions, update_clip and update_clips, an edit plan), `one_colour_per_person` gives every person (a
//! subtitle label: "Officer:", "Tabitha:") one colour everywhere: their subtitles' labels, their intro captions and
//! their quotes, by their role (the team's code: officers teal, suspects yellow, medics purple…), people near in time
//! never alike. A person keeps the colour they have while it's their role's; the agent's part is who is who (one
//! label per person) and, where the story says, their role. A colour picked for a person (update_clips with person and
//! color: a channel's own code, "officers are blue") is `chosen` in the cast and stays theirs over their role's:
//! everyone else keeps clear of it.
//!
//! A subtitled (Repack-style) video's subtitles carry no label: each is the person its clip name says ("Subtitle ·
//! Lauren Wambles (Suspect)") and its text is in their colour. Both kinds end up in `project.people` with a stable id
//! every clip of theirs names (`person`), and `Project::validate` refuses a save where one of a person's clips isn't
//! in their colour, so no writer can split a person again. White subtitles (a courtroom video's, the in-video look's)
//! stay white.

use std::collections::BTreeMap;

use edit_core::{Clip, ClipContent, Project, Rgba};
use serde_json::{json, Value};

use crate::captions_core::{hex, hex_of, subtitle_name};
use crate::mcp::tools::project::CAPTION_PREFIX;
use crate::speakers;

/// Clip names that mark words said by a person, so they take that person's colour.
pub const SUBTITLE_PREFIX: &str = "Subtitle · ";
/// A quote or claim list of someone's words: "Quote · Tabitha".
pub const QUOTE_PREFIX: &str = "Quote · ";
/// Seconds two people's lines must be apart for them to share a colour.
pub const APART_IN_TIME: f64 = 120.0;

/// How many times each was seen.
type Tally = BTreeMap<String, usize>;

/// "Officer:" → "officer": who a label is, whatever its case or colon.
pub fn person_key(label: &str) -> String {
    label.trim().trim_end_matches(':').trim().to_lowercase()
}

fn add(tally: &mut Tally, key: &str) {
    *tally.entry(key.to_owned()).or_default() += 1;
}

/// The most seen of a tally (ties: the first in order).
fn most(tally: &Tally) -> Option<&String> {
    let best = tally.values().max()?;
    tally
        .iter()
        .find(|(_, count)| *count == best)
        .map(|(key, _)| key)
}

/// Everything known about one person on screen.
#[derive(Default)]
struct Person {
    /// The label as shown ("Officer:"), by spelling.
    shown: Tally,
    /// Lines (subtitles and captions).
    lines: usize,
    /// Their colours now, by how many lines use each.
    colours: Tally,
    /// The transcript names their lines came from ("Tabitha (Mother)").
    names: Tally,
    /// When they're on screen (frames).
    spans: Vec<(i64, i64)>,
    /// Their role as the cast has it (set by hand, or as first worked out), which decides their colour.
    role: Option<String>,
    /// The colour picked for them, which stays whatever their role's is.
    chosen: Option<String>,
}

/// What a clip says of whose words it is.
enum Words {
    /// A subtitle: its person and the transcript name it came from.
    Subtitle { key: String, from: Option<String> },
    /// An intro caption, by the transcript name of its speaker.
    Caption(String),
    /// A quote or claim list, named for its person.
    Quote(String),
}

fn words_of(clip: &Clip) -> Option<Words> {
    let ClipContent::Text { style, .. } = &clip.content else {
        return None;
    };
    let name = clip.name.as_deref().unwrap_or_default();
    let subtitle = name.strip_prefix(SUBTITLE_PREFIX);
    if let Some(label) = &style.label {
        return Some(Words::Subtitle {
            key: person_key(&label.text),
            from: subtitle.map(str::to_owned),
        });
    }
    let keyed = |who: &str| Some(person_key(who)).filter(|key| !key.is_empty());
    if let Some(who) = subtitle {
        return Some(Words::Subtitle {
            key: keyed(who)?,
            from: Some(who.trim().to_owned()),
        });
    }
    if let Some(who) = name.strip_prefix(CAPTION_PREFIX) {
        return Some(Words::Caption(who.trim().to_owned()));
    }
    Some(Words::Quote(keyed(name.strip_prefix(QUOTE_PREFIX)?)?))
}

/// The person `words` are: an intro caption's speaker is the label their subtitles carry (the same transcript name),
/// else their first name or role.
fn key_of(words: &Words, subtitled: &BTreeMap<String, Tally>) -> String {
    match words {
        Words::Subtitle { key, .. } | Words::Quote(key) => key.clone(),
        Words::Caption(who) => subtitled
            .get(who)
            .and_then(most)
            .cloned()
            .unwrap_or_else(|| person_key(&subtitle_name(who))),
    }
}

/// Who a cast entry is, as people are keyed here.
fn cast_key(person: &edit_core::Person) -> String {
    person_key(if person.label.is_empty() {
        &person.name
    } else {
        &person.label
    })
}

/// Gives every person one colour across the video, and keeps `project.people` and every clip's `person` to match.
/// Returns each person with their colour and how many clips changed.
pub fn one_colour_per_person(project: &mut Project) -> Value {
    // Which person each transcript name's subtitles are under.
    let mut subtitled: BTreeMap<String, Tally> = BTreeMap::new();
    for words in project.clips.iter().filter_map(words_of) {
        if let Words::Subtitle {
            key,
            from: Some(from),
        } = &words
        {
            add(subtitled.entry(from.clone()).or_default(), key);
        }
    }
    let mut people: BTreeMap<String, Person> = BTreeMap::new();
    for clip in &project.clips {
        let (ClipContent::Text { style, .. }, Some(words)) = (&clip.content, words_of(clip)) else {
            continue;
        };
        let key = key_of(&words, &subtitled);
        let from = match words {
            Words::Subtitle { from, .. } => from,
            Words::Caption(who) => Some(who),
            Words::Quote(_) => continue,
        };
        if key.is_empty() {
            continue;
        }
        let person = people.entry(key).or_default();
        let label = style.label.as_ref();
        if let Some(label) = label {
            add(&mut person.shown, &label.text);
        }
        person.lines += 1;
        add(
            &mut person.colours,
            &hex_of(label.map_or(style.color, |label| label.color)),
        );
        if let Some(from) = from {
            add(&mut person.names, &from);
        }
        person.spans.push((clip.start, clip.end()));
    }
    if people.is_empty() {
        for clip in &mut project.clips {
            clip.person = None;
        }
        project.people.clear();
        return json!([]);
    }
    // A role the cast already gives someone stays theirs (the agent sets the story's ones: a mother who is the
    // suspect is yellow, not a witness's orange).
    for entry in &project.people {
        if let Some(person) = people.get_mut(&cast_key(entry)) {
            if !entry.role.is_empty() {
                person.role = Some(entry.role.clone());
            }
            if entry.chosen {
                person.chosen = Some(entry.color.clone());
            }
        }
    }
    let colours = assign(&people, project.fps());
    // Without a label a Repack-style line's words carry the colour, but a courtroom video's and the in-video look's
    // stay white.
    let in_video = project.subtitle_look.as_deref() == Some("in_video");
    let white = crate::addons::has(project, "courtroom-text") || in_video;
    let plain = white && !in_video && project.style != edit_core::Style::Courtroom;
    let mut changed = Tally::new();
    for clip in &mut project.clips {
        let Some(words) = words_of(clip) else {
            continue;
        };
        let ClipContent::Text { style, .. } = &mut clip.content else {
            continue;
        };
        let subtitle = matches!(words, Words::Subtitle { .. });
        if subtitle && style.label.is_none() && white {
            continue;
        }
        let key = key_of(&words, &subtitled);
        let Some(colour) = colours.get(&key) else {
            continue;
        };
        let worn = match &mut style.label {
            Some(label) if subtitle => &mut label.color,
            _ => &mut style.color,
        };
        if hex_of(*worn) != *colour {
            let Rgba([.., alpha]) = *worn;
            let Rgba([r, g, b, _]) = hex(colour).unwrap_or(Rgba::WHITE);
            *worn = Rgba([r, g, b, alpha]);
            add(&mut changed, &key);
        }
    }
    let order = by_lines(&people);
    let ids = cast(project, &order, &colours);
    for clip in &mut project.clips {
        // White because the channel has the courtroom add-on: nobody's, or the save is refused for its colour.
        let unlabelled =
            matches!(&clip.content, ClipContent::Text { style, .. } if style.label.is_none());
        clip.person = words_of(clip)
            .filter(|words| !(plain && unlabelled && matches!(words, Words::Subtitle { .. })))
            .and_then(|words| ids.get(&key_of(&words, &subtitled)).cloned());
    }
    order
        .iter()
        .map(|(key, person)| {
            let mut entry = json!({
                "label": most(&person.shown).unwrap_or(key),
                "colour": colours.get(*key),
                "lines": person.lines,
                "recoloured": changed.get(*key).copied().unwrap_or(0),
            });
            let merged = merged_into(key, person);
            if let (false, Some(fields)) = (merged.is_empty(), entry.as_object_mut()) {
                fields.insert("other_voices_under_this_label".into(), json!(merged));
            }
            entry
        })
        .collect()
}

/// Everyone, most lines first (ties in the order of their keys).
fn by_lines(people: &BTreeMap<String, Person>) -> Vec<(&String, &Person)> {
    let mut order: Vec<_> = people.iter().collect();
    order.sort_by_key(|(_, person)| std::cmp::Reverse(person.lines));
    order
}

/// `project.people` for `order` in their `colours`: each keeps the id they had (matched by label, or name when
/// unlabelled), a newcomer gets the next free "p<n>". Returns each key's id.
fn cast(
    project: &mut Project,
    order: &[(&String, &Person)],
    colours: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let before: BTreeMap<String, String> = project
        .people
        .iter()
        .map(|person| (cast_key(person), person.id.clone()))
        .collect();
    let mut next = project
        .people
        .iter()
        .filter_map(|person| person.id.strip_prefix('p')?.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    let mut people = Vec::new();
    for (key, person) in order {
        let Some(colour) = colours.get(*key) else {
            continue;
        };
        let id = before
            .get(*key)
            .filter(|id| !ids.values().any(|taken| taken == *id))
            .cloned()
            .unwrap_or_else(|| {
                next += 1;
                format!("p{}", next - 1)
            });
        ids.insert((*key).clone(), id.clone());
        let label = most(&person.shown).cloned();
        let role = role_of(key, person);
        people.push(edit_core::Person {
            id,
            name: most(&person.names).cloned().unwrap_or_else(|| {
                label.as_ref().map_or_else(
                    || (*key).clone(),
                    |label| subtitle_name(label.trim_end_matches(':')),
                )
            }),
            label: label.unwrap_or_default(),
            role: if role == "other" { String::new() } else { role },
            color: colour.clone(),
            chosen: person.chosen.is_some(),
            names: person.names.keys().cloned().collect(),
        });
    }
    project.people = people;
    ids
}

/// The role a person's names point to ("Tabitha (Mother)" → witness), for the colour they start from.
fn role_of(key: &str, person: &Person) -> String {
    if let Some(role) = &person.role {
        return role.clone();
    }
    let mut roles = Tally::new();
    for (name, count) in &person.names {
        let role = speakers::role_from_label(name);
        if role != "other" {
            *roles.entry(role.to_owned()).or_default() += count;
        }
    }
    most(&roles)
        .cloned()
        .unwrap_or_else(|| speakers::role_from_label(key).to_owned())
}

/// Colours for `people` by role, the team's code: most lines first, each person keeps the colour they have while it
/// is one of their role's shades and nobody near them in time has it; else they take their role's first shade free
/// near them; past those, a light spare that stands apart from everyone's; past those, whoever's furthest away in time
/// shares. A colour standing apart isn't enough (a doctor in a suspect's yellow): it has to say who they are.
fn assign(people: &BTreeMap<String, Person>, fps: f64) -> BTreeMap<String, String> {
    struct Cast<'a> {
        key: &'a String,
        person: &'a Person,
        role: String,
        woman: bool,
        /// Their role's shades (none when nobody knows their role), leaving out a white `Project::validate` refuses them.
        shades: Vec<&'static str>,
    }
    let mut order: Vec<Cast> = by_lines(people)
        .into_iter()
        .map(|(key, person)| {
            let mut names = vec![key.as_str()];
            names.extend(
                person
                    .shown
                    .keys()
                    .chain(person.names.keys())
                    .map(String::as_str),
            );
            Cast {
                key,
                person,
                role: role_of(key, person),
                woman: speakers::woman(&names),
                shades: Vec::new(),
            }
        })
        .collect();
    let victim = order.iter().any(|one| one.role == "victim");
    for one in &mut order {
        let own = speakers::palette(&one.role, victim, one.woman);
        if *own != speakers::OTHER {
            let white = matches!(one.role.as_str(), "bystander" | "witness" | "narrator");
            let mine = own.iter().filter(|shade| white || !whitish(shade));
            one.shades = mine.copied().collect();
        }
    }
    let near = |a: &Person, b: &Person| gap_between(&a.spans, &b.spans) < APART_IN_TIME * fps;
    let mut taken: Vec<(String, &Person)> = Vec::new();
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    // A shade of one's role: free unless someone near in time has it, or was given one that looks like it.
    let shade_free = |taken: &[(String, &Person)], colour: &str, person: &Person| {
        taken.iter().all(|(other, holder)| {
            let alike = other == colour
                || (holder.chosen.is_some() && speakers::apart(colour, other) < speakers::DISTINCT);
            !alike || !near(person, holder)
        })
    };
    // An extra colour: apart from everyone's taken near in time.
    let extra_free = |taken: &[(String, &Person)], colour: &str, person: &Person| {
        taken.iter().all(|(other, holder)| {
            !near(person, holder) || speakers::apart(colour, other) >= speakers::DISTINCT
        })
    };
    // First the colours picked for people, then everyone who keeps their own, so a newcomer never moves them on.
    for one in &order {
        if let Some(chosen) = &one.person.chosen {
            taken.push((chosen.clone(), one.person));
            out.insert(one.key.clone(), chosen.clone());
        }
    }
    for one in &order {
        if out.contains_key(one.key) {
            continue;
        }
        let Some(own) = most(&one.person.colours) else {
            continue;
        };
        let allowed = speakers::allowed(&one.role, own, one.woman);
        let of_role = one.shades.contains(&own.as_str())
            // Her own pink stays, whichever pink it is.
            || (one.woman && speakers::pinkish(own) && extra_free(&taken, own, one.person))
            || (one.shades.is_empty() && !whitish(own) && extra_free(&taken, own, one.person));
        if of_role && allowed && shade_free(&taken, own, one.person) {
            taken.push((own.clone(), one.person));
            out.insert(one.key.clone(), own.clone());
        }
    }
    for one in &order {
        if out.contains_key(one.key) {
            continue;
        }
        let shade = one
            .shades
            .iter()
            .find(|shade| shade_free(&taken, shade, one.person));
        let extra = || {
            speakers::OTHER
                .iter()
                .chain(&speakers::SPARE)
                .find(|extra| {
                    speakers::allowed(&one.role, extra, one.woman)
                        && extra_free(&taken, extra, one.person)
                })
        };
        let colour = shade.or_else(extra).copied().unwrap_or_else(|| {
            let from = if one.shades.is_empty() {
                &speakers::OTHER[..]
            } else {
                &one.shades
            };
            furthest_in_time(one.person, &taken, from)
        });
        taken.push((colour.to_owned(), one.person));
        out.insert(one.key.clone(), colour.to_owned());
    }
    out
}

/// The transcript voices under `key`'s label that are by their names someone else ("Kevin (Father)" or "Sister 3"
/// under "Tabitha:"; a bare role like "Mother" may be anyone): never merged silently, the report lists them so the
/// agent confirms who is who.
fn merged_into(key: &str, person: &Person) -> Vec<String> {
    person
        .names
        .keys()
        .filter(|name| {
            let named = name.contains(" (") || name.contains(|one: char| one.is_ascii_digit());
            named && person_key(&subtitle_name(name)) != key
        })
        .cloned()
        .collect()
}

/// White or a near-white grey: the words' own colour, so nobody's unless their role's shades have it.
pub fn whitish(colour: &str) -> bool {
    let (l, a, b) = speakers::lab(colour);
    l > 85.0 && a.hypot(b) < 15.0
}

/// The least gap (frames) between two people's lines on the timeline.
fn gap_between(a: &[(i64, i64)], b: &[(i64, i64)]) -> f64 {
    a.iter()
        .flat_map(|(s1, e1)| b.iter().map(move |(s2, e2)| (s2 - e1).max(s1 - e2).max(0)))
        .min()
        .map_or(f64::INFINITY, |gap| gap as f64)
}

/// More people than colours: the one whose people are on screen furthest (in time) from `person`, then the one with
/// the fewest lines, so a shared colour is never seen twice in the same scene.
fn furthest_in_time(
    person: &Person,
    taken: &[(String, &Person)],
    colours: &[&'static str],
) -> &'static str {
    let held = |colour: &str| {
        let holders = taken.iter().filter(|(own, _)| own == colour);
        holders.fold((f64::INFINITY, 0), |(nearest, lines), (_, holder)| {
            (
                nearest.min(gap_between(&person.spans, &holder.spans)),
                lines + holder.lines,
            )
        })
    };
    colours
        .iter()
        .copied()
        .max_by(|a, b| {
            let (a, b) = (held(a), held(b));
            a.0.total_cmp(&b.0).then(b.1.cmp(&a.1))
        })
        .unwrap_or("#ffffff")
}

/// Each label's line count, colours and the transcript names its lines came from, for get_edit_context: "Tabitha:":
/// "257 lines #ff4d59 (from Mother, Tabitha (Mother))".
pub fn summary(project: &Project) -> Value {
    let mut out: BTreeMap<&str, (usize, Tally, Tally)> = BTreeMap::new();
    for clip in &project.clips {
        let ClipContent::Text { style, .. } = &clip.content else {
            continue;
        };
        let Some(label) = &style.label else {
            continue;
        };
        let (lines, colours, names) = out.entry(&label.text).or_default();
        *lines += 1;
        add(colours, &hex_of(label.color));
        if let Some(from) = clip
            .name
            .as_deref()
            .and_then(|name| name.strip_prefix(SUBTITLE_PREFIX))
        {
            add(names, from);
        }
    }
    let joined = |tally: &Tally, with: &str| {
        let keys: Vec<&str> = tally.keys().map(String::as_str).collect();
        keys.join(with)
    };
    out.iter()
        .map(|(label, (lines, colours, names))| {
            let said = format!(
                "{lines} lines {} (from {})",
                joined(colours, " + "),
                joined(names, ", ")
            );
            ((*label).to_owned(), json!(said))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speakers::{apart, pinkish, DISTINCT};

    /// A text clip of half a second or so in `colour`, with a name label when given one.
    fn text(id: &str, start: i64, name: &str, label: Option<&str>, colour: &str) -> Clip {
        let worn = hex(colour).unwrap();
        let mut style = json!({"size": 96, "weight": 700, "color": worn});
        if let Some(label) = label {
            style["color"] = json!([1, 1, 1, 1]);
            style["label"] = json!({"text": label, "color": worn, "size": 26});
        }
        serde_json::from_value(json!({
            "id": id, "track": "v9", "start": start, "duration": 30, "name": name,
            "type": "text", "text": "words", "style": style,
        }))
        .unwrap()
    }

    fn labelled(id: &str, start: i64, from: &str, label: &str, colour: &str) -> Clip {
        text(
            id,
            start,
            &format!("{SUBTITLE_PREFIX}{from}"),
            Some(label),
            colour,
        )
    }

    fn project(clips: Vec<Clip>) -> Project {
        let settings = serde_json::from_value(json!({"width": 1920, "height": 1080, "fps": 30}));
        let mut out = Project::new("p".into(), "t".into(), settings.unwrap());
        out.clips = clips;
        out
    }

    fn colour(project: &Project, id: &str) -> String {
        let ClipContent::Text { style, .. } = &project.clip(id).unwrap().content else {
            panic!("{id} isn't text");
        };
        hex_of(
            style
                .label
                .as_ref()
                .map_or(style.color, |label| label.color),
        )
    }

    #[test]
    fn one_person_one_colour_and_no_two_people_alike() {
        // One officer in three teals, a child in two colours, and one orange on a child and a neighbour.
        let mut clips: Vec<Clip> = (0..6)
            .map(|i| labelled(&format!("o{i}"), i * 40, "Officer", "Officer:", "#00e5c7"))
            .collect();
        clips.extend([
            labelled("o6", 300, "Sinclair (Officer)", "Officer:", "#b5f8ee"),
            labelled("o7", 340, "Officer", "Officer:", "#009e8c"),
            labelled("c1", 400, "Child 2", "Child:", "#e57e00"),
            labelled("c2", 440, "Child", "Child:", "#3ddc84"),
            labelled("c3", 480, "Child 2", "Child:", "#e57e00"),
            labelled("n1", 520, "Neighbor", "Neighbor:", "#e57e00"),
            labelled("n2", 560, "Neighbor", "Neighbor:", "#e57e00"),
            labelled("n3", 600, "Neighbor", "Neighbor:", "#e57e00"),
            labelled("n4", 640, "Neighbor", "Neighbor:", "#e57e00"),
            // A doctor in a teal too near the officer's.
            labelled("d1", 700, "Como (Doctor)", "Doctor:", "#4dffbf"),
            // The intro caption of the named officer, and a quote of the child's.
            text("cap", 0, "Caption · Sinclair (Officer)", None, "#b5f8ee"),
            text("q", 0, "Quote · Child", None, "#ffffff"),
        ]);
        let mut edit = project(clips);
        let report = one_colour_per_person(&mut edit);
        assert_eq!(report.as_array().unwrap().len(), 4);
        for id in ["o0", "o1", "o6", "o7", "cap"] {
            assert_eq!(colour(&edit, id), "#00e5c7", "{id}");
        }
        assert_eq!(colour(&edit, "c2"), colour(&edit, "c1"));
        assert_eq!(colour(&edit, "q"), colour(&edit, "c1"));
        // The neighbour (more lines) keeps the orange; the child moves off it.
        assert_eq!(colour(&edit, "n1"), "#e57e00");
        let people = ["o0", "c1", "n1", "d1"].map(|id| colour(&edit, id));
        for (i, a) in people.iter().enumerate() {
            for b in &people[i + 1..] {
                assert!(apart(a, b) >= DISTINCT, "{a} vs {b}");
            }
        }
        // A second run changes nothing.
        let before = edit.clone();
        one_colour_per_person(&mut edit);
        assert_eq!(edit, before);
    }

    #[test]
    fn an_official_is_never_pink_unless_she_is_a_woman() {
        let mut edit = project(vec![
            labelled("o1", 0, "Schweickart (Officer)", "Schweickart:", "#ff66d1"),
            labelled("o2", 40, "Schweickart (Officer)", "Schweickart:", "#ff66d1"),
            labelled("m1", 80, "Mother", "Mom:", "#ff66d1"),
        ]);
        one_colour_per_person(&mut edit);
        assert_eq!(colour(&edit, "o1"), "#00e5c7");
        assert_eq!(colour(&edit, "m1"), "#e57e00");
        let mut edit = project(vec![
            labelled("s1", 0, "Morocco (Sergeant)", "Female Sergeant:", "#0090e5"),
            labelled(
                "s2",
                40,
                "Morocco (Sergeant)",
                "Female Sergeant:",
                "#0090e5",
            ),
            labelled("o1", 120, "Schweickart (Officer)", "Officer 2:", "#ff66d1"),
        ]);
        one_colour_per_person(&mut edit);
        assert!(pinkish(&colour(&edit, "s1")));
        assert!(!pinkish(&colour(&edit, "o1")));
    }

    #[test]
    fn never_white_and_merged_voices_are_named() {
        let mut edit = project(vec![
            labelled("s1", 0, "Sister 2", "Sister 2:", "#ffffff"),
            labelled("s2", 40, "Sister 2", "Sister 2:", "#ffffff"),
            labelled("m1", 80, "Mother", "Tabitha:", "#ff4d59"),
            labelled("m2", 120, "Tabitha (Mother)", "Tabitha:", "#ff4d59"),
            labelled("k1", 160, "Kevin (Father)", "Tabitha:", "#ff4d59"),
        ]);
        let before = summary(&edit);
        assert_eq!(
            before["Tabitha:"],
            "3 lines #ff4d59 (from Kevin (Father), Mother, Tabitha (Mother))"
        );
        let report = one_colour_per_person(&mut edit);
        assert!(!whitish(&colour(&edit, "s1")));
        let tabitha = report
            .as_array()
            .unwrap()
            .iter()
            .find(|one| one["label"] == "Tabitha:");
        assert_eq!(
            tabitha.unwrap()["other_voices_under_this_label"],
            json!(["Kevin (Father)"])
        );
    }

    #[test]
    fn colours_follow_the_role_and_people_near_in_time_never_share() {
        let mut roles = project(vec![
            labelled("d1", 0, "Como (Doctor)", "Doctor:", "#ffff00"),
            labelled("s1", 40, "Sergeant", "Sergeant:", "#e57e00"),
            labelled("r1", 80, "Ray (Sergeant)", "Ray:", "#f0b2ff"),
            labelled("w1", 120, "Social Worker", "Social worker:", "#ff66d1"),
            labelled("o1", 160, "Officer", "Officer:", "#00e5c7"),
        ]);
        one_colour_per_person(&mut roles);
        assert_eq!(
            ["d1", "w1", "o1"].map(|id| colour(&roles, id)),
            ["#f33bff", "#f78cff", "#00e5c7"]
        );
        // Two sergeants: the leaders' blue and its paler shade.
        let mut blues = ["s1", "r1"].map(|id| colour(&roles, id));
        blues.sort();
        assert_eq!(blues, ["#0090e5", "#5cb6f0"]);
        // Someone the cast names as the suspect is yellow.
        let ray = roles.people.iter_mut().find(|one| one.label == "Ray:");
        ray.unwrap().role = "suspect".into();
        one_colour_per_person(&mut roles);
        assert_eq!(colour(&roles, "r1"), "#ffff00");
        // 22 people of no known role, a minute apart: everyone near in time differs.
        let mut clips = Vec::new();
        for person in 0..22_i64 {
            for line in 0..30 - person {
                let (id, who) = (format!("p{person}-{line}"), format!("Person {person}"));
                let start = person * 1800 + line * 31;
                clips.push(labelled(&id, start, &who, &format!("{who}:"), "#ffffff"));
            }
        }
        let mut edit = project(clips);
        one_colour_per_person(&mut edit);
        for person in 1..22 {
            let own = colour(&edit, &format!("p{person}-0"));
            assert_ne!(
                own,
                colour(&edit, &format!("p{}-0", person - 1)),
                "{person}"
            );
            assert!(!whitish(&own));
        }
    }

    #[test]
    fn suspects_keep_red_only_when_nobody_said_so_and_they_never_meet() {
        // Three cases ten minutes apart, each recoloured red on purpose; a detective beside the first is red too.
        let red = "#eb2929";
        let mut clips = Vec::new();
        for (index, who) in (0..).zip(["Stephanie", "Grant", "Trey"]) {
            for line in 0..20 {
                let id = format!("{who}-{line}");
                let start = index * 18_000 + line * 60;
                clips.push(labelled(&id, start, who, &format!("{who}:"), red));
            }
        }
        for line in 0..5 {
            let id = format!("det-{line}");
            clips.push(labelled(
                &id,
                30 + line * 60,
                "Detective",
                "Detective:",
                red,
            ));
        }
        let mut edit = project(clips);
        one_colour_per_person(&mut edit);
        for who in ["Stephanie-0", "Grant-0", "Trey-0"] {
            assert_eq!(colour(&edit, who), red);
        }
        assert_ne!(colour(&edit, "det-0"), red);
        // Suspects are yellow whatever they were given, two side by side in two shades.
        let mut clips = Vec::new();
        for line in 0..6 {
            let (a, b) = (format!("a-{line}"), format!("b-{line}"));
            clips.push(labelled(
                &a,
                line * 60,
                "Stephanie (Suspect)",
                "Stephanie:",
                red,
            ));
            let start = line * 60 + 30;
            clips.push(labelled(&b, start, "Grant Hardin (Suspect)", "Grant:", red));
        }
        let mut edit = project(clips);
        one_colour_per_person(&mut edit);
        assert_eq!(
            ["a-0", "b-0"].map(|id| colour(&edit, id)),
            ["#fff47a", "#ffff00"]
        );
    }

    #[test]
    fn a_colour_picked_for_someone_stays_and_others_keep_clear_of_it() {
        let mut edit = project(vec![
            labelled("o1", 0, "Hale (Officer)", "Hale:", "#00e5c7"),
            labelled("o2", 40, "Hale (Officer)", "Hale:", "#00e5c7"),
            labelled("s1", 80, "Ray (Sergeant)", "Ray:", "#0090e5"),
        ]);
        one_colour_per_person(&mut edit);
        assert_eq!(colour(&edit, "s1"), "#0090e5");
        let hale = edit.people.iter_mut().find(|one| one.label == "Hale:");
        let hale = hale.unwrap();
        hale.color = "#0090e5".into();
        hale.chosen = true;
        one_colour_per_person(&mut edit);
        assert_eq!(
            ["o1", "o2"].map(|id| colour(&edit, id)),
            ["#0090e5", "#0090e5"]
        );
        // The sergeant beside him gives up the leaders' blue.
        assert!(apart(&colour(&edit, "s1"), "#0090e5") >= DISTINCT);
        // New lines of his, and another run, keep it.
        edit.clips
            .push(labelled("o3", 120, "Hale (Officer)", "Hale:", "#00e5c7"));
        one_colour_per_person(&mut edit);
        assert_eq!(colour(&edit, "o3"), "#0090e5");
        assert!(edit.people.iter().any(|one| one.chosen));
    }

    fn repack(id: &str, start: i64, who: &str, colour: &str) -> Clip {
        text(id, start, &format!("{SUBTITLE_PREFIX}{who}"), None, colour)
    }

    #[test]
    fn repack_subtitles_people_get_one_colour_and_an_id_each() {
        let mut edit = project(vec![
            repack("a", 0, "Travis Lawson (Agent)", "#00e5c7"),
            repack("b", 30, "Travis Lawson (Agent)", "#009e8c"),
            repack("c", 60, "Agent (green shirt)", "#0090e5"),
            repack("d", 90, "Officer (door)", "#3ddc84"),
            repack("e", 120, "Lauren Wambles (Suspect)", "#ffffff"),
        ]);
        one_colour_per_person(&mut edit);
        let before = edit.people.clone();
        assert_eq!(before.len(), 4);
        for clip in &edit.clips {
            let person = before
                .iter()
                .find(|one| Some(&one.id) == clip.person.as_ref());
            assert_eq!(colour(&edit, &clip.id), person.unwrap().color);
        }
        let colours: std::collections::BTreeSet<&String> =
            before.iter().map(|one| &one.color).collect();
        assert_eq!(colours.len(), 4);
        // A re-run keeps everyone's id and colour; a newcomer gets a new id, gone when they go.
        edit.clips.push(repack("f", 150, "Dispatcher", "#00e5c7"));
        one_colour_per_person(&mut edit);
        assert!(before.iter().all(|one| edit.people.contains(one)));
        let fresh = edit.people.iter().find(|one| one.name == "Dispatcher");
        let fresh = fresh.unwrap().id.clone();
        assert!(before.iter().all(|one| one.id != fresh));
        edit.clips.retain(|clip| clip.id != "f");
        one_colour_per_person(&mut edit);
        assert_eq!(edit.people, before);
    }

    #[test]
    fn a_relabelled_line_moves_to_the_person_its_label_names() {
        let mut edit = project(vec![
            labelled("a", 0, "Officer", "Officer:", "#00e5c7"),
            labelled("b", 30, "Mother", "Tabitha:", "#e57e00"),
            labelled("c", 60, "Mother", "Tabitha:", "#e57e00"),
        ]);
        one_colour_per_person(&mut edit);
        let id = |edit: &Project, label: &str| {
            let person = edit.people.iter().find(|one| one.label == label);
            person.unwrap().id.clone()
        };
        let tabitha = id(&edit, "Tabitha:");
        // The agent says line c was the officer's after all.
        if let ClipContent::Text { style, .. } = &mut edit.clips[2].content {
            style.label.as_mut().unwrap().text = "Officer:".into();
        }
        one_colour_per_person(&mut edit);
        assert_eq!(edit.clips[2].person, Some(id(&edit, "Officer:")));
        assert_eq!(colour(&edit, "c"), colour(&edit, "a"));
        assert_eq!(id(&edit, "Tabitha:"), tabitha);
    }

    #[test]
    fn a_courtroom_videos_unlabelled_subtitles_keep_their_words_white() {
        let white = |style, look: Option<&str>| {
            let mut edit = project(vec![
                repack("j1", 0, "Judge", "#ffffff"),
                repack("t1", 40, "Trooper", "#ffffff"),
            ]);
            edit.style = style;
            edit.subtitle_look = look.map(str::to_owned);
            one_colour_per_person(&mut edit);
            ["j1", "t1"].map(|id| colour(&edit, id)) == ["#ffffff", "#ffffff"]
        };
        assert!(white(edit_core::Style::Courtroom, None));
        assert!(white(edit_core::Style::Bodycam, Some("in_video")));
        assert!(!white(edit_core::Style::Bodycam, None));
    }

    #[test]
    fn two_dispatchers_at_once_get_colours_a_save_takes() {
        let mut edit = project(
            (0..3)
                .map(|n| {
                    repack(
                        &format!("d{n}"),
                        n * 40,
                        &format!("Dispatch {n}"),
                        "#ffffff",
                    )
                })
                .collect(),
        );
        one_colour_per_person(&mut edit);
        assert_eq!(edit.people.len(), 3);
        assert!(
            edit.people.iter().all(|one| !whitish(&one.color)),
            "{:?}",
            edit.people
        );
    }
}
