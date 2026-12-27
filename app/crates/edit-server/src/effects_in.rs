//! An edit's coded effects in another language (languages.ts `codedEffects`): each effect on the timeline copied with
//! the words a viewer sees put into the language by Claude, and rendered, beside the edit's own
//! (`effects/<name>-<code>/`, its unchanged files linked rather than copied). The edit keeps playing its own; the
//! language's entry for each clip names the copy's media.
//!
//! Claude only says pieces of the code to replace (`find`, `replace`), and only a whole string or an element's text is
//! taken (`only_words`): the code itself can't change. An effect with no words to translate keeps its own render. It's
//! made from the code as rendered, so the edit's own renders are waited for first (effects/ready.rs), and made again
//! when that render changes (`made_from`). One still rendering, or whose code is on another computer, stays as the edit
//! has it, said in the report's `left`.

use crate::fields::Fields as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use edit_core::{ClipContent, InLanguage, Project};
use serde_json::{json, Value};

use crate::ask_claude::{self, Question};
use crate::effects::{self, look, ready, render};
use crate::in_language::language_name;
use crate::languages::{made_from, rules, up_to_date};
use crate::App;

/// A file bigger than this is data, never read for words.
const WORDS_MOST_BYTES: u64 = 400_000;
/// Effects put into a language at once.
const AT_ONCE: usize = 4;

/// Whether an effect's file can hold words a viewer sees: its page and scripts, not its data (sound levels, a tracked
/// path) or marks. `scene.json`: a title or card Edit's own compositor draws.
fn holds_words(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let ends = |all: &[&str]| all.iter().any(|end| name.ends_with(end));
    (ends(&[".html", ".htm", ".js", ".mjs"]) || name == effects::FAST_ENTRY)
        && !ends(&[".wave.js", ".levels.js", ".track.js"])
}

/// A replacement Claude may make in an effect's code: a whole string literal with its quotes, or an element's text
/// between its tags.
fn only_words(find: &str, replace: &str) -> bool {
    let ends = |text: &str| Some((text.chars().next()?, text.chars().next_back()?));
    let simple = |text: &str| {
        let Some((start, _)) = ends(text) else {
            return false;
        };
        let Some(body) = text.get(1..text.len().saturating_sub(1)) else {
            return false;
        };
        match start {
            '>' => !body.contains(['<', '>']),
            _ => {
                !body.contains(start)
                    && !body.contains(char::from(92))
                    && !body.contains("${")
                    && !body.contains(['<', '>', '\r', '\n'])
            }
        }
    };
    simple(find)
        && simple(replace)
        && find.chars().count() >= 3
        && replace.chars().count() >= 2
        && matches!(
            ends(find),
            Some(('"', '"') | ('\'', '\'') | ('`', '`') | ('>', '<'))
        )
        && ends(find) == ends(replace)
}

/// An effect shown on the timeline and not in the language yet.
#[derive(Clone)]
struct Shown {
    media: String,
    from: String,
    clips: Vec<String>,
}

/// The effects on the timeline not (up to date) in `code`, by name.
fn shown_now(project: &Project, code: &str) -> BTreeMap<String, Shown> {
    let language = project.languages.get(code);
    let mut by_name: BTreeMap<String, Shown> = BTreeMap::new();
    for clip in &project.clips {
        let ClipContent::Video { media, .. } = &clip.content else {
            continue;
        };
        let Some(media) = project.media(media) else {
            continue;
        };
        let entry = language.and_then(|language| language.clips.get(&clip.id));
        let (Some(name), false) = (&media.effect, up_to_date(clip, entry, Some(media))) else {
            continue;
        };
        let shown = by_name.entry(name.clone()).or_insert_with(|| Shown {
            media: media.id.clone(),
            from: made_from(clip, Some(media)).unwrap_or_default(),
            clips: Vec::new(),
        });
        shown.clips.push(clip.id.clone());
    }
    by_name
}

/// Whether every effect of `project` is in `code`.
pub fn all_in(project: &Project, code: &str) -> bool {
    shown_now(project, code).is_empty()
}

/// The coded effects on the timeline not yet in `code`, each copied with its words in the language and rendered, as
/// entries by clip id.
pub async fn made(
    app: &Arc<App>,
    id: &str,
    code: &str,
    left: &mut Vec<String>,
) -> Result<BTreeMap<String, InLanguage>, String> {
    let shown = || {
        app.store
            .get(id)
            .map(|live| shown_now(&live.project, code))
            .ok_or_else(|| "no such project".to_owned())
    };
    let first = shown()?;
    let mut entries = BTreeMap::new();
    if first.is_empty() {
        return Ok(entries);
    }
    // Each is copied from its code as rendered: the edit's own renders first. Those that can't be are said below.
    let names = first.into_keys().collect();
    let _ = ready::renders(app, id, Some(&names), ready::MOST, None).await;
    let shown = shown()?;
    let unready: Vec<String> = ready::unready(app, id, None)
        .await?
        .into_iter()
        .map(|one| one.name)
        .collect();
    let mut work = Vec::new();
    for (name, shown) in shown {
        let late = unready.contains(&name);
        work.push(async move {
            let made = if late {
                Err(format!(
                    "the {name} effect is still rendering, so it isn't in {} yet",
                    language_name(code)
                ))
            } else {
                effect_in(app, id, &name, code)
                    .await
                    .map_err(|why| format!("the {name} effect: {why}"))
            };
            (shown, made)
        });
    }
    for (shown, made) in crate::seats::at_once(work, AT_ONCE).await {
        match made {
            Err(why) => left.push(why),
            Ok(media) => {
                let media = media.unwrap_or_else(|| shown.media.clone());
                for clip in shown.clips {
                    let entry = InLanguage {
                        from: shown.from.clone(),
                        media: Some(media.clone()),
                        ..InLanguage::default()
                    };
                    entries.insert(clip, entry);
                }
            }
        }
    }
    Ok(entries)
}

/// The files of effect folder `dir` that can hold words, read.
fn words_files(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let listed = effects::files_in(dir).map_err(|error| error.to_string())?;
    listed
        .into_iter()
        .filter(|(path, bytes, _)| holds_words(path) && *bytes <= WORDS_MOST_BYTES)
        .map(
            |(path, _, _)| match std::fs::read_to_string(dir.join(&path)) {
                Ok(text) => Ok((path, text)),
                Err(error) => Err(format!("{path}: {error}")),
            },
        )
        .collect()
}

/// `files` with Claude's `changes` made, only those whose text changed.
fn changed(files: &[(String, String)], changes: &Value) -> BTreeMap<String, String> {
    let mut edits: BTreeMap<String, String> = BTreeMap::new();
    for change in changes.as_array().into_iter().flatten() {
        let field = |name: &str| change.string(name);
        let (Some(file), Some(find), Some(replace)) =
            (field("file"), field("find"), field("replace"))
        else {
            continue;
        };
        let Some((_, own)) = files.iter().find(|(path, _)| path == file) else {
            continue;
        };
        let text = edits.get(file).unwrap_or(own);
        if find != replace && only_words(find, replace) && text.contains(find) {
            let text = text.replace(find, replace);
            edits.insert(file.to_owned(), text);
        }
    }
    edits
}

/// `dir` copied into `into` (linked where it can be: an effect can hold footage), the files in `edits` as they say.
fn copied(dir: &Path, into: &Path, edits: &BTreeMap<String, String>) -> Result<(), String> {
    let said = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    // Never overwrite a user's effect with the same name, even on a retry.
    std::fs::create_dir(into).map_err(|error| said(into, error))?;
    for (path, _, _) in effects::files_in(dir).map_err(|error| said(dir, error))? {
        let (from, to) = (dir.join(&path), into.join(&path));
        if let Some(folder) = to.parent() {
            std::fs::create_dir_all(folder).map_err(|error| said(folder, error))?;
        }
        let put = match edits.get(&path) {
            Some(text) => std::fs::write(&to, text),
            None => {
                std::fs::hard_link(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(|_| ()))
            }
        };
        put.map_err(|error| said(&to, error))?;
    }
    Ok(())
}

/// The folder an effect's copy in `code` goes by: names are at most 40 characters.
fn copy_name(name: &str, code: &str) -> String {
    let own: String = name.chars().take(39 - code.len()).collect();
    format!("{own}-{code}")
}

fn system(code: &str) -> String {
    [
        rules(code),
        String::new(),
        "The files are the code of one animated graphic drawn over the video (a web page). Put every word a viewer sees on screen into the language, and nothing else.".to_owned(),
        "Answer `changes`, each with `file`, `find` and `replace`:".to_owned(),
        "- `find` is an exact piece of that file holding words a viewer sees: a whole string literal with its quotes (\"Disorderly conduct\", 'Outcome:', `Charges`) or an element's text with the brackets around it (>Arrested and charged<). It must appear in the file exactly as written.".to_owned(),
        "- `replace` is the same piece with those words in the language: the same quotes or brackets, the same escapes, the same ${…} and HTML tags inside it.".to_owned(),
        "- Never change code: names of variables, functions, CSS classes and ids, file names, font names, colours, numbers, keys, comments. Words only a programmer reads (an error message, a console line) stay as they are.".to_owned(),
        "- A name, a number, a time or a date written in digits stays as it is. Each line stays about as long as its English: it's drawn in the same box. Keep line breaks where they are.".to_owned(),
        "No words a viewer sees: no changes.".to_owned(),
    ]
    .join("\n")
}

/// Effect `name` with its words in `code`: its copy's media id once rendered, or `None` when it has no words to put in
/// it.
async fn effect_in(
    app: &Arc<App>,
    id: &str,
    name: &str,
    code: &str,
) -> Result<Option<String>, String> {
    let dir = effects::folder(&app.store, id, name)?;
    if !dir.join(effects::ENTRY).is_file() && !dir.join(effects::FAST_ENTRY).is_file() {
        return Err("its code is on another computer".to_owned());
    }
    let reading = dir.clone();
    let files = tokio::task::spawn_blocking(move || words_files(&reading))
        .await
        .map_err(|error| error.to_string())??;
    if files.is_empty() {
        return Ok(None);
    }
    let listed: Vec<Value> = files
        .iter()
        .map(|(path, text)| json!({ "path": path, "text": text }))
        .collect();
    let text = json!({ "type": "string" });
    let schema = json!({
        "type": "object",
        "properties": { "changes": { "type": "array", "items": {
            "type": "object",
            "properties": { "file": text, "find": text, "replace": text },
            "required": ["file", "find", "replace"],
        } } },
        "required": ["changes"],
    });
    let question = Question::new(
        ask_claude::OPUS,
        &system(code),
        json!({ "files": listed }).to_string(),
        &format!("Claude opus translating the {name} effect into {code}"),
    )
    .with_schema(schema);
    let answer = ask_claude::ask_json(app, question).await?;
    let edits = changed(&files, answer.get("changes").unwrap_or(&Value::Null));
    if edits.is_empty() {
        return Ok(None);
    }
    let mut copy = copy_name(name, code);
    if effects::folder(&app.store, id, &copy)?.exists() {
        let suffix = crate::transcribe::uuid();
        let prefix: String = name.chars().take(25).collect();
        copy = format!(
            "{prefix}-{}-{code}",
            suffix.chars().take(8).collect::<String>()
        );
    }
    let into: PathBuf = effects::folder(&app.store, id, &copy)?;
    tokio::task::spawn_blocking(move || copied(&dir, &into, &edits))
        .await
        .map_err(|error| error.to_string())??;
    let (media, _) = look::add(app, id, &copy).await?;
    rendered(app, id, &copy, &media).await?;
    Ok(Some(media))
}

/// Waits for the copy `name` (not on the timeline itself, so nothing else starts it) to be rendered from its code.
async fn rendered(app: &Arc<App>, id: &str, name: &str, media: &str) -> Result<(), String> {
    let began = std::time::Instant::now();
    loop {
        let (worker, project, own) = (Arc::clone(app), id.to_owned(), name.to_owned());
        let key = tokio::task::spawn_blocking(move || {
            worker.effects.code_now(&worker.store, &project, &own, true)
        })
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "its copy is gone".to_owned())?;
        let live = app.store.get(id).ok_or("no such project")?;
        let placed = live
            .project
            .media(media)
            .and_then(|one| one.effect_key.clone());
        if placed.as_deref() == Some(key.as_str()) {
            return Ok(());
        }
        match app.effects.renders.state(id, name, &key) {
            Some(said) if said.starts_with("its render failed") => return Err(said),
            Some(_) => {}
            None => {
                render::render_now(app, id, name, &key).ok_or("Edit is stopping")?;
            }
        }
        if began.elapsed() > ready::MOST {
            return Err("it's still rendering".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_graphic_prompt_preserves_proper_names_in_every_language() {
        for code in ["es", "de"] {
            assert!(system(code).contains(
                "Proper names of agencies, units, departments and places stay exactly as written in the source, in every language."
            ));
        }
    }

    #[test]
    fn only_words_a_viewer_sees_are_replaced() {
        assert!(!only_words("'Arrested'", "'x'; hack('"));
        assert!(!only_words(">Text<", ">Text<script><"));
        let page = "<b class=\"Charges\">Charges</b><script>const t = 'Arrested';</script>";
        let files = vec![("scene.html".to_owned(), page.to_owned())];
        let changes = json!([
            { "file": "scene.html", "find": ">Charges<", "replace": ">Cargos<" },
            { "file": "scene.html", "find": "'Arrested'", "replace": "'Detenido'" },
            { "file": "scene.html", "find": "const t", "replace": "let t" },
            { "file": "scene.html", "find": "'Arrested'", "replace": "'x'; hack('" },
            { "file": "other.js", "find": "'a b'", "replace": "'c d'" },
        ]);
        assert_eq!(
            changed(&files, &changes)
                .get("scene.html")
                .map(String::as_str),
            Some("<b class=\"Charges\">Cargos</b><script>const t = 'Detenido';</script>")
        );
        assert!(!only_words("''", "'a'") && !only_words("\"a\"", "'a'"));
    }

    #[test]
    fn data_is_never_read_for_words_and_a_copys_name_fits() {
        assert!(holds_words("scene.html") && holds_words("lib/words.mjs"));
        assert!(!holds_words("voice.wave.js") && !holds_words("photo.jpg"));
        let name = copy_name(&"a".repeat(40), "es");
        assert!(name.len() <= 40 && name.ends_with("-es"));
        assert!(effects::valid_name(&name));
    }

    #[test]
    fn a_copy_links_what_it_doesnt_change() {
        let dir = tempfile::tempdir().expect("a folder");
        let (own, into) = (dir.path().join("own"), dir.path().join("own-es"));
        std::fs::create_dir_all(own.join("lib")).expect("made");
        std::fs::write(own.join("scene.html"), ">Hi there<").expect("written");
        std::fs::write(own.join("lib/a.js"), "1").expect("written");
        let edits = BTreeMap::from([("scene.html".to_owned(), ">Hola<".to_owned())]);
        copied(&own, &into, &edits).expect("copied");
        let read = |path: PathBuf| std::fs::read_to_string(path).expect("read");
        assert_eq!(read(into.join("scene.html")), ">Hola<");
        assert_eq!(read(into.join("lib/a.js")), "1");
        assert_eq!(read(own.join("scene.html")), ">Hi there<");
    }
}
