//! One edit, many languages (@edit/types languages.ts; Sphe, Dec 9): a project's `languages` say what each clip says
//! in another language. `in_language` is the edit as it exports in one language, the same edit the page's player
//! draws: a text clip's words and label (and their word times), a voice-over's take, a window's frame or an effect's
//! render drawn with that language's words. A clip whose own words changed since it was translated (`from` no longer
//! what it says) plays as the edit has it until it's translated again (the Bun server's languages.ts; Slice 6a here).
//!
//! Worked on the project's JSON, as the TypeScript works on its object, so every field it doesn't touch is kept as
//! it was.

use edit_core::Project;
use serde_json::{Map, Value};

/// The language every edit is made in.
pub const ORIGINAL: &str = "en";

/// Each language as its own speakers name it, for file names.
pub const LANGUAGE_NAMES: [(&str, &str); 8] = [
    ("en", "English"),
    ("es", "Español"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("pt", "Português"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
];

pub fn language_name(code: &str) -> String {
    LANGUAGE_NAMES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or_else(|| code.to_uppercase(), |(_, name)| (*name).to_owned())
}

/// Names used in English status messages.
pub(crate) fn english_name(code: &str) -> &str {
    match code {
        "en" => "English",
        "es" => "Spanish",
        "de" => "German",
        "fr" => "French",
        "pt" => "Portuguese",
        "it" => "Italian",
        "nl" => "Dutch",
        "pl" => "Polish",
        _ => code,
    }
}

/// Whether `code` is a language Edit makes edits in (other than the edit's own).
pub fn known(code: &str) -> bool {
    code != ORIGINAL && LANGUAGE_NAMES.iter().any(|(known, _)| *known == code)
}

/// `path` for the edit in `code`: "Name (Español).mp4" (languages.ts `pathIn`); the edit's own keeps its name.
pub fn path_in(path: &str, code: Option<&str>) -> String {
    let Some(code) = code.filter(|code| !code.is_empty() && *code != ORIGINAL) else {
        return path.to_owned();
    };
    let name = language_name(code);
    // The extension: a dot and letters or digits at the very end (case-insensitive), else none.
    let ending = path
        .rfind('.')
        .and_then(|at| path.get(at..))
        .filter(|ending| {
            ending.len() > 1 && ending.chars().skip(1).all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap_or("");
    let stem = path.get(..path.len() - ending.len()).unwrap_or(path);
    format!("{stem} ({name}){ending}")
}

fn kind(clip: &Map<String, Value>) -> &str {
    clip.get("type").and_then(Value::as_str).unwrap_or("")
}

/// What a clip says now (a text clip's words and label, a voice-over's take); `None`: nothing to translate.
fn says_now(clip: &Map<String, Value>) -> Option<String> {
    match kind(clip) {
        "text" => {
            let text = clip.get("text").and_then(Value::as_str).unwrap_or("");
            let label = clip
                .get("style")
                .and_then(|style| style.get("label"))
                .filter(|label| !label.is_null())
                .and_then(|label| label.get("text"))
                .and_then(Value::as_str);
            Some(match label {
                Some(label) => format!("{text}\n— {label}"),
                None => text.to_owned(),
            })
        }
        "audio" => clip.get("media").and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

/// What a clip's entry in a language is made from (`madeFrom`): what it says, or the picture a video clip shows.
fn made_from(clip: &Map<String, Value>, media: Option<&Value>) -> Option<String> {
    let said = says_now(clip);
    if said.is_some() || kind(clip) != "video" {
        return said;
    }
    let own = clip.get("media").and_then(Value::as_str).unwrap_or("");
    match media
        .and_then(|media| media.get("effect"))
        .and_then(Value::as_str)
    {
        Some(_) => Some(format!(
            "{own} {}",
            media
                .and_then(|media| media.get("effect_key"))
                .and_then(Value::as_str)
                .unwrap_or("")
        )),
        None => Some(own.to_owned()),
    }
}

/// The edit in `code` (the project itself for its own language, or one it isn't in).
pub fn in_language(project: &Project, code: &str) -> Project {
    if code == ORIGINAL || !project.languages.contains_key(code) {
        return project.clone();
    }
    let Ok(mut value) = serde_json::to_value(project) else {
        return project.clone();
    };
    let media: Map<String, Value> = value
        .get("media")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|one| {
                    one.get("id")
                        .and_then(Value::as_str)
                        .map(|id| (id.to_owned(), one.clone()))
                })
                .collect()
        })
        .unwrap_or_default();
    let entries = value
        .get("languages")
        .and_then(|languages| languages.get(code))
        .and_then(|language| language.get("clips"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let Some(Value::Array(clips)) = value.get_mut("clips") else {
        return project.clone();
    };
    for clip in clips.iter_mut() {
        let Some(clip) = clip.as_object_mut() else {
            continue;
        };
        let id = clip.get("id").and_then(Value::as_str).unwrap_or("");
        let Some(entry) = entries.get(id).and_then(Value::as_object) else {
            continue;
        };
        let own_media = (kind(clip) == "video")
            .then(|| clip.get("media").and_then(Value::as_str))
            .flatten()
            .and_then(|id| media.get(id));
        let from = entry.get("from").and_then(Value::as_str);
        if from.is_none() || from.map(str::to_owned) != made_from(clip, own_media) {
            continue;
        }
        let text = entry.get("text").and_then(Value::as_str);
        let take = entry
            .get("media")
            .and_then(Value::as_str)
            .filter(|take| media.contains_key(*take));
        match kind(clip) {
            "text" => {
                if let (Some(label), Some(Value::Object(style))) = (
                    entry.get("label").and_then(Value::as_str),
                    clip.get_mut("style"),
                ) {
                    if let Some(Value::Object(said)) = style.get_mut("label") {
                        said.insert("text".to_owned(), Value::String(label.to_owned()));
                    }
                }
                if let Some(text) = text {
                    clip.insert("text".to_owned(), Value::String(text.to_owned()));
                }
                // Word times belong to the words they were made for: new words keep theirs, else they show whole.
                match entry.get("word_times") {
                    Some(times) if !times.is_null() => {
                        clip.insert("word_times".to_owned(), times.clone());
                    }
                    _ if text.is_some() => {
                        clip.remove("word_times");
                    }
                    _ => {}
                }
                let shift = entry.get("shift").and_then(Value::as_f64).unwrap_or(0.0);
                if shift != 0.0 {
                    if let Some(Value::Object(transform)) = clip.get_mut("transform") {
                        let x = transform.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                        transform.insert("x".to_owned(), Value::from(x + shift));
                    }
                    if let Some(Value::Array(keys)) =
                        clip.get_mut("keyframes").and_then(|keys| keys.get_mut("x"))
                    {
                        for key in keys.iter_mut() {
                            if let Some(Value::Number(at)) = key.get("value") {
                                let moved = at.as_f64().unwrap_or(0.0) + shift;
                                if let Some(key) = key.as_object_mut() {
                                    key.insert("value".to_owned(), Value::from(moved));
                                }
                            }
                        }
                    }
                }
            }
            "audio" => {
                if let Some(take) = take {
                    // Its take from the start, at the speed that fits it; the original's mutes and quiet edges were the
                    // edit's own words'.
                    clip.remove("mutes");
                    clip.remove("lowered");
                    clip.remove("room");
                    clip.insert("media".to_owned(), Value::String(take.to_owned()));
                    clip.insert("source_in".to_owned(), Value::from(0));
                    if let Some(speed) = entry.get("speed").filter(|speed| speed.is_number()) {
                        clip.insert("speed".to_owned(), speed.clone());
                    }
                }
            }
            "video" => {
                if let Some(take) = take {
                    clip.insert("media".to_owned(), Value::String(take.to_owned()));
                }
            }
            _ => {}
        }
    }
    serde_json::from_value(value).unwrap_or_else(|_| project.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_is_named_into_the_file() {
        assert_eq!(path_in("/x/Name.mp4", Some("es")), "/x/Name (Español).mp4");
        assert_eq!(path_in("/x/Name", Some("de")), "/x/Name (Deutsch)");
        assert_eq!(path_in("/x/Name.mp4", Some("en")), "/x/Name.mp4");
        assert_eq!(path_in("/x/Name.mp4", None), "/x/Name.mp4");
        assert!(known("es"));
        assert!(!known("en"));
        assert!(!known("xx"));
    }

    #[test]
    fn text_up_to_date_in_a_language_is_drawn_in_it_and_stale_text_as_the_edit_has_it() {
        let mut project: Project = serde_json::from_value(serde_json::json!({
            "version": 1, "id": "p", "name": "P", "settings": {"width": 320, "height": 180, "fps": 30},
            "tracks": [{"id": "t1", "kind": "video", "name": "Text"}],
            "media": [],
            "clips": [
                {"id": "a", "track": "t1", "start": 0, "duration": 30, "type": "text", "text": "Hello"},
                {"id": "b", "track": "t1", "start": 30, "duration": 30, "type": "text", "text": "Changed"}
            ],
            "languages": {"es": {"clips": {
                "a": {"text": "Hola", "from": "Hello"},
                "b": {"text": "Viejo", "from": "Old"}
            }}}
        }))
        .unwrap();
        let spanish = in_language(&project, "es");
        let said: Vec<Value> = spanish
            .clips
            .iter()
            .map(|clip| serde_json::to_value(clip).unwrap()["text"].clone())
            .collect();
        assert_eq!(said, vec![Value::from("Hola"), Value::from("Changed")]);
        assert_eq!(in_language(&project, "en"), project);
        project.languages.clear();
        assert_eq!(in_language(&project, "es"), project);
    }
}
