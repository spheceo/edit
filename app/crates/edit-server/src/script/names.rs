//! A script's side of its case's names (script/names.ts; the listing itself is `crate::names`): what they're read from
//! (its recordings' titles, its research, its narration), kept in the script's `names.json`, and `one_spelling`, which
//! holds its narration to the case's spelling of each person.

use std::collections::HashMap;
use std::path::Path;

use regex::Regex;
use serde_json::Value;

use super::store;
use crate::names::Source;
use crate::App;

/// The names of `script`'s case, listed from its titles, `research` and narration; none when nothing is saved.
pub async fn of(app: &App, dir: &Path, script: &Value, research: Option<&Value>) -> Vec<String> {
    crate::names::names_for(
        app,
        store::text(script, "id"),
        store::text(script, "title"),
        &sources(script, research),
        &dir.join("names.json"),
    )
    .await
}

/// What was saved for a script's case: its recordings' titles (they often carry the right spelling before any article
/// does), its research, then its narration once written.
fn sources(script: &Value, research: Option<&Value>) -> Vec<Source> {
    let mut out: Vec<Source> = store::parts(script)
        .iter()
        .map(|part| store::text(part, "title"))
        .filter(|title| !title.trim().is_empty())
        .enumerate()
        .map(|(index, title)| Source {
            title: format!("Video {} title: {title}", index + 1),
            text: title.to_owned(),
        })
        .collect();
    let articles = research
        .and_then(|one| one.get("articles"))
        .and_then(Value::as_array);
    for article in articles.into_iter().flatten() {
        let facts: Vec<&str> = article
            .get("facts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let text = format!("{}\n{}", store::text(article, "summary"), facts.join("\n"));
        if !text.trim().is_empty() {
            out.push(Source {
                title: store::text(article, "title").to_owned(),
                text,
            });
        }
    }
    let mut said: Vec<&str> = Vec::new();
    for clip in store::clips(script) {
        said.extend(clip.get("narration").and_then(Value::as_str));
        let notes = clip.get("notes").and_then(Value::as_array);
        said.extend(
            notes
                .into_iter()
                .flatten()
                .map(|note| store::text(note, "text")),
        );
    }
    let narration = said.join("\n").trim().to_owned();
    if narration.chars().count() >= 40 {
        out.push(Source {
            title: "The script".to_owned(),
            text: narration,
        });
    }
    out
}

/// A first name close enough to the case's spelling to be the same person misheard, never a relative: within two
/// letters.
fn close_enough(given: &str, right: &str) -> bool {
    let letters = |text: &str| -> Vec<char> {
        text.to_lowercase()
            .chars()
            .filter(|char| char.is_alphabetic())
            .collect()
    };
    let (a, b) = (letters(given), letters(right));
    if a.is_empty() || b.is_empty() || a == b || a.len().abs_diff(b.len()) > 2 {
        return false;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, one) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for (j, other) in b.iter().enumerate() {
            let up = row.get(j + 1).copied().unwrap_or(usize::MAX - 1) + 1;
            let left = next.get(j).copied().unwrap_or(usize::MAX - 1) + 1;
            let across = row.get(j).copied().unwrap_or(usize::MAX - 1) + usize::from(one != other);
            next.push(up.min(left).min(across));
        }
        row = next;
    }
    row.last().is_some_and(|distance| *distance <= 2)
}

/// Narration under one spelling of each person.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spelled {
    pub text: String,
    /// "Darrel Burton → Darrell Burton".
    pub fixed: Vec<String>,
    /// Same-surname forms left for the producer to check.
    pub variants: Vec<String>,
}

const ROLES: [&str; 16] = [
    "detective",
    "officer",
    "deputy",
    "sheriff",
    "sergeant",
    "lieutenant",
    "captain",
    "judge",
    "prosecutor",
    "attorney",
    "lawyer",
    "doctor",
    "mr",
    "ms",
    "mrs",
    "dr",
];

/// One spelling of each person in `text`, as the case's own `names` spell them. A first name within two letters of the
/// right one before the same surname is that person misheard, and is rewritten; anything further is only flagged.
pub fn one_spelling(text: &str, names: &[String]) -> Spelled {
    let mut people: Vec<(String, String)> = Vec::new();
    for name in names {
        let words: Vec<&str> = name.split_whitespace().collect();
        // Middle names and initials are sources' detail; narration's ordinary form is first and surname.
        if let [first, .., surname] = words.as_slice() {
            let known = people
                .iter()
                .any(|(_, one)| one.to_lowercase() == surname.to_lowercase());
            if !known {
                people.push(((*first).to_owned(), (*surname).to_owned()));
            }
        }
    }
    let mut done = Spelled {
        text: text.to_owned(),
        ..Spelled::default()
    };
    let mut variants: Vec<String> = Vec::new();
    let mut seen_as: HashMap<String, ()> = HashMap::new();
    for (first, surname) in &people {
        let Ok(form) = Regex::new(&format!(
            r"\b(\p{{Lu}}[\p{{L}}'’-]*)\s+{}\b",
            regex::escape(surname)
        )) else {
            continue;
        };
        let full = format!("{first} {surname}");
        let out = form.replace_all(&done.text, |found: &regex::Captures| {
            let whole = found.get(0).map_or("", |one| one.as_str()).to_owned();
            let given = found.get(1).map_or("", |one| one.as_str());
            let lower = given.to_lowercase();
            if lower == first.to_lowercase() || ROLES.contains(&lower.as_str()) {
                return whole;
            }
            let seen = format!("{given} {surname}");
            if close_enough(given, first) {
                let fix = format!("{seen} → {full}");
                if !done.fixed.contains(&fix) {
                    done.fixed.push(fix);
                }
                seen_as.insert(seen.to_lowercase(), ());
                return full.clone();
            }
            if !variants
                .iter()
                .any(|one| one.to_lowercase() == seen.to_lowercase())
            {
                variants.push(seen);
            }
            whole
        });
        done.text = out.into_owned();
    }
    variants.retain(|one| !seen_as.contains_key(&one.to_lowercase()));
    done.variants = variants;
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(names: &[&str]) -> Vec<String> {
        names.iter().map(|one| (*one).to_owned()).collect()
    }

    #[test]
    fn a_misheard_first_name_is_put_right_and_a_relative_only_flagged() {
        let names = all(&["Darrell Wayne Burton", "Burton"]);
        let done = one_spelling(
            "Darrel Burton called. Detective Burton came, then Samantha Burton and Darrell Burton.",
            &names,
        );
        assert_eq!(
            done.text,
            "Darrell Burton called. Detective Burton came, then Samantha Burton and Darrell Burton."
        );
        assert_eq!(done.fixed, ["Darrel Burton → Darrell Burton"]);
        assert_eq!(done.variants, ["Samantha Burton"]);
    }
}
