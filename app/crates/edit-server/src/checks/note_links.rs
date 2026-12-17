//! Match the sources requested by directing notes with research already
//! brought in and media actually used on the timeline (note_links.ts).
use std::{collections::HashSet, sync::LazyLock};

use edit_core::{Project, ScriptBlock};
use regex::Regex;
use serde_json::{json, Value};

use crate::script::{plan::start_hint, preview::drive_file_id, sources::video_id};

static URL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s)<>"'\]]+"#).ok());

fn page_key(raw: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(raw.trim_end_matches(['.', ',', ';', ':', '!', '?'])).ok()?;
    // Bound archive unwrapping even for an invalid nested reference.
    for _ in 0..4 {
        let host = url.host_str()?;
        let host = ["www.", "mobile.", "m."]
            .iter()
            .find_map(|prefix| host.strip_prefix(prefix))
            .unwrap_or(host);
        let path = crate::script::decode(&url.path().replace('+', "%2B"));
        let path = path.trim_end_matches('/');
        if host == "web.archive.org" {
            if let Some((_, inner)) = path
                .strip_prefix("/web/")
                .and_then(|rest| rest.split_once('/'))
            {
                url = reqwest::Url::parse(inner)
                    .or_else(|_| reqwest::Url::parse(&format!("https://{inner}")))
                    .ok()?;
                continue;
            }
        }
        if matches!(host, "x.com" | "twitter.com") {
            if let Some((_, status)) = path.split_once("/status/") {
                let digits: String = status.chars().take_while(char::is_ascii_digit).collect();
                if !digits.is_empty() {
                    return Some(format!("x.com/status/{digits}"));
                }
            }
            return Some(format!("x.com{}", path.to_lowercase()));
        }
        return Some(format!("{host}{path}"));
    }
    None
}

#[derive(PartialEq, Eq, Hash, Clone, Debug)]
enum Source {
    Video(String),
    Drive(String),
    Page(String),
}

fn source(url: &str) -> Option<Source> {
    video_id(url)
        .map(Source::Video)
        .or_else(|| drive_file_id(url).map(Source::Drive))
        .or_else(|| page_key(url).map(Source::Page))
}

struct Found {
    sources: Vec<Source>,
    range: Option<(f64, f64)>,
    landed: Option<String>,
    shown: bool,
}

fn found_sources(project: &Project, saved: &Value) -> Vec<Found> {
    let Some(records) = saved.as_object().filter(|one| !one.is_empty()) else {
        return Vec::new();
    };
    // Effects can use media nested several levels down.
    fn walk(value: &Value, used: &mut HashSet<String>) {
        match value {
            Value::String(id) => {
                used.insert(id.clone());
            }
            Value::Array(values) => values.iter().for_each(|v| walk(v, used)),
            Value::Object(map) => map.values().for_each(|v| walk(v, used)),
            _ => {}
        }
    }
    let mut used = HashSet::new();
    walk(
        &serde_json::to_value(&project.clips).unwrap_or_default(),
        &mut used,
    );
    // A legacy screenshot or scroll clip still represents its original.
    for media in &project.media {
        if used.contains(&media.id) {
            if let Some((id, _)) = media
                .name
                .strip_prefix("retro-")
                .or_else(|| media.name.strip_prefix("Scroll · "))
                .and_then(|name| name.split_once('-'))
            {
                if project.media(id).is_some() {
                    used.insert(id.to_owned());
                }
            }
        }
    }
    records
        .iter()
        .filter(|(_, item)| item.is_object())
        .map(|(key, item)| {
            let urls = ["url", "asked"]
                .into_iter()
                .filter_map(|field| item.get(field).and_then(Value::as_str));
            let mut sources: Vec<_> = urls.filter_map(source).collect();
            let mut range = item
                .get("start")
                .and_then(Value::as_f64)
                .zip(item.get("end").and_then(Value::as_f64));
            if let Some(mut parts) = key.strip_prefix("range:").map(|rest| rest.split(':')) {
                if let (Some(id), Some(from), Some(to)) = (parts.next(), parts.next(), parts.next())
                {
                    sources.push(Source::Video(id.to_owned()));
                    range = from.parse().ok().zip(to.parse().ok()).or(range);
                }
            }
            let shown = ["media", "avatar"]
                .into_iter()
                .filter_map(|field| item.get(field).and_then(Value::as_str))
                .any(|id| used.contains(id))
                || item
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| {
                        let words: String = text.chars().take(40).collect();
                        words.chars().count() >= 12
                            && used.iter().any(|value| value.contains(&words))
                    });
            Found {
                sources,
                range,
                landed: item.get("url").and_then(Value::as_str).and_then(page_key),
                shown,
            }
        })
        .collect()
}

fn short(value: &str, max: usize) -> String {
    if value.chars().count() > max {
        format!("{}…", value.chars().take(max - 3).collect::<String>())
    } else {
        value.to_owned()
    }
}

pub(super) fn issues(project: &Project, research: impl FnOnce() -> Value) -> Vec<Value> {
    let (Some(script), Some(urls)) = (project.script.as_ref(), URL.as_ref()) else {
        return Vec::new();
    };
    let found = std::sync::LazyLock::new(|| found_sources(project, &research()));
    let mut out = Vec::new();
    for (block, one) in script.blocks.iter().enumerate() {
        let (notes, clip, words) = match one {
            ScriptBlock::Footage { notes, clip, .. } => (notes, clip.as_deref(), None),
            ScriptBlock::Narration {
                notes,
                clip,
                voiceover,
                text,
                ..
            } => (notes, clip.as_deref().or(voiceover.as_deref()), Some(text)),
        };
        for note in notes {
            if !note.contains("http")
                || urls
                    .replace_all(note, "")
                    .chars()
                    .all(|c| c.is_whitespace() || "()[].,;:*-".contains(c))
            {
                continue;
            }
            let mut seen = HashSet::new();
            for matched in urls.find_iter(note) {
                let url = matched
                    .as_str()
                    .trim_end_matches(['.', ',', ';', ':', '!', '?']);
                let Some(key) = source(url) else { continue };
                let when = if matches!(key, Source::Video(_)) {
                    start_hint(url).map(|ms| ms / 1000.0)
                } else {
                    None
                };
                if !seen.insert((key.clone(), when.map(f64::to_bits))) {
                    continue;
                }
                let mut brought = false;
                let shown = found
                    .iter()
                    .filter(|one| {
                        one.sources.contains(&key)
                            && when
                                .zip(one.range)
                                .is_none_or(|(t, (from, to))| t >= from - 1.5 && t <= to + 1.0)
                    })
                    .any(|item| {
                        brought = true;
                        // A page capture can land at another address. Never use
                        // this fallback for videos: it would merge unrelated ranges.
                        item.shown
                            || (matches!(key, Source::Page(_))
                                && item.landed.is_some()
                                && found
                                    .iter()
                                    .any(|other| other.landed == item.landed && other.shown))
                    });
                if shown {
                    continue;
                }
                let fix = match key {
                    Source::Video(_) => "import_broll that range, inspect it with look_at_media, then place it at the note's words",
                    Source::Drive(_) => "import_broll the Drive link, then do what the note says with it at its words",
                    Source::Page(_) => "capture_evidence the page, then do what the note says at its words",
                };
                let mut issue = json!({"kind":"note_link_unused","block":block,"link":url,"note":short(note,260),"state":if brought {"brought in, not on the timeline"} else {"not brought in"},"fix":fix});
                if let Some(clip) = clip.and_then(|id| project.clip(id)) {
                    crate::script::store::object(&mut issue)
                        .insert("start".into(), json!(clip.start));
                }
                if let Some(text) = words {
                    crate::script::store::object(&mut issue)
                        .insert("words".into(), json!(short(text, 120)));
                }
                out.push(issue);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::tests::Edit;

    #[test]
    fn notes_distinguish_requested_ranges_from_other_imports_and_bare_links() {
        let mut edit = Edit::new("bodycam");
        edit.value["script"] = json!({"blocks":[{"kind":"narration","text":"Opening","clip":"c1","notes":[
            "Show https://www.youtube.com/watch?v=fyBRZzYWpBA&t=8 and https://youtu.be/fyBRZzYWpBA?t=8.",
            "https://example.com/citation",
            "Highlight https://example.com/amp"
        ]}]});
        let mut saved =
            json!({"range:fyBRZzYWpBA:8:20":{"media":"m1","url":"https://youtu.be/fyBRZzYWpBA"}});
        let flags = issues(&edit.project(), || saved.clone());
        assert_eq!(flags.len(), 2);
        assert_eq!(
            flags.first().unwrap()["state"],
            "brought in, not on the timeline"
        );
        assert_eq!(flags.last().unwrap()["state"], "not brought in");
        edit.clip("video", "c1", "v1", (30, 90), json!({"media":"m1"}));
        let flags = issues(&edit.project(), || saved.clone());
        assert_eq!(flags.len(), 1);
        assert_eq!(flags.first().unwrap()["start"], 30);
        saved["capture:a"] =
            json!({"asked":"https://example.com/amp","url":"https://www.example.com/id"});
        saved["capture:b"] = json!({"url":"https://example.com/id/","media":"m1"});
        assert!(issues(&edit.project(), || saved.clone()).is_empty());
        saved["range:fyBRZzYWpBA:8:20"]["media"] = json!("m2");
        saved["range:fyBRZzYWpBA:30:60"] =
            json!({"media":"m1","url":"https://youtu.be/fyBRZzYWpBA"});
        assert_eq!(issues(&edit.project(), || saved).len(), 1);
    }

    #[test]
    fn a_source_is_identified_across_archives_and_changed_handles() {
        assert_eq!(
            page_key("https://web.archive.org/web/*/https://www.youtube.com/@Example/").as_deref(),
            Some("youtube.com/@Example")
        );
        assert_eq!(
            page_key("https://twitter.com/old/status/123?s=20"),
            page_key("https://x.com/new/status/123")
        );
        assert!(matches!(
            source("https://drive.google.com/file/d/1Fk0yZZ-8j97jI9PoeEbdOtmJ2iO29nYJ/view"),
            Some(Source::Drive(_))
        ));
    }
}
