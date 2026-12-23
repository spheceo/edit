//! `case_files`: what else is in the Drive folder a script was made from. Script mode takes its videos, sound and PDFs
//! and leaves the rest (evidence photos by the hundred, spreadsheets); the edit's agent finds here what it wants of them
//! while it researches: lists them by folder, looks at photos, reads a document. Nothing is added to the edit by
//! looking: `import_broll` brings in the one it picks, by its link.
//!
//! The folders are the ones the script's own links name (its source, a compilation's cases, the Doc's notes).

use std::collections::BTreeMap;

use futures_util::future::join_all;

use crate::drive_import::{self, Found};
use crate::mcp::registry::{text, Answer, Content, ToolCall};
use crate::mcp::tools::common::{blocking, live, strings};
use crate::App;

/// The most files listed, and photos looked at, in one call.
const LISTED: usize = 200;
const LOOKED_AT: usize = 8;
/// The most folders a script's links are followed to.
const CASES: usize = 20;
/// A photo's longest side as it's shown.
const SIDE: u32 = 1024;
/// The most of a file brought down to look at it.
const MOST_BYTES: u64 = 100_000_000;
/// The most of a document's words given at once.
const WORDS: usize = 60_000;

/// The Drive folders `script` names, each once, as it names them.
fn folders_named(script: &str) -> Vec<String> {
    static LINK: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"drive\.google\.com/[A-Za-z0-9/_-]*?folders/([A-Za-z0-9_-]{10,})").ok()
    });
    let mut out: Vec<String> = Vec::new();
    for found in LINK.iter().flat_map(|link| link.captures_iter(script)) {
        if let Some(id) = found.get(1).map(|id| id.as_str().to_owned()) {
            if !out.contains(&id) && out.len() < CASES {
                out.push(id);
            }
        }
    }
    out
}

/// The folders of the case `project` is an edit of.
async fn folders_of(app: &App, project: &str) -> Result<Vec<String>, String> {
    let live = live(app, project)?;
    let Some(script) = live.project.script.as_ref() else {
        return Err("this edit wasn't made from a script, so it has no case folder".to_owned());
    };
    let mut named = serde_json::to_string(script).unwrap_or_default();
    if let Some(id) = script
        .source
        .as_deref()
        .and_then(crate::project_script::script_of_source)
    {
        let written = crate::script_handoff::fetch_script(app, id).await?;
        named = format!("{written}\n{named}");
    }
    let folders = folders_named(&named);
    if folders.is_empty() {
        return Err("no Google Drive folder is linked in this edit's script".to_owned());
    }
    Ok(folders)
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn kind_of(one: &Found) -> &'static str {
    let ext = extension(&one.file.name);
    if one.kind.starts_with("image/")
        || edit_engine::media::is_image_path(std::path::Path::new(&one.file.name))
    {
        "photo"
    } else if drive_import::recording(&ext, &one.kind) {
        "recording"
    } else {
        "document"
    }
}

fn size_of(bytes: Option<u64>) -> String {
    match bytes {
        None => String::new(),
        Some(bytes) if bytes >= 1_000_000 => format!(" ({:.1} MB)", bytes as f64 / 1e6),
        Some(bytes) => format!(" ({} KB)", (bytes / 1000).max(1)),
    }
}

/// The files wanted, listed: each folder's count first, then `LISTED` of them from `offset`.
fn list(all: &[Found], kind: Option<&str>, query: &str, offset: usize) -> String {
    let query = query.to_lowercase();
    let wanted: Vec<&Found> = all
        .iter()
        // What script mode took already is the edit's footage: only when it's asked for.
        .filter(|one| kind.map_or(kind_of(one) != "recording", |kind| kind_of(one) == kind))
        .filter(|one| {
            query.split_whitespace().all(|word| {
                format!("{}/{}", one.within, one.file.name)
                    .to_lowercase()
                    .contains(word)
            })
        })
        .collect();
    if wanted.is_empty() {
        return "no such files in the case's folder".to_owned();
    }
    let mut folders: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for one in &wanted {
        *folders.entry((&one.within, kind_of(one))).or_default() += 1;
    }
    let mut out = format!("{} files the script didn't take in:\n", wanted.len());
    if kind == Some("recording") {
        out = format!("{} recordings:\n", wanted.len());
    }
    let place = |within: &str| {
        if within.is_empty() {
            "(top)".to_owned()
        } else {
            within.to_owned()
        }
    };
    for ((within, kind), count) in &folders {
        out.push_str(&format!(
            "- {}: {count} {kind}{}\n",
            place(within),
            if *count == 1 { "" } else { "s" }
        ));
    }
    let shown: Vec<&&Found> = wanted.iter().skip(offset).take(LISTED).collect();
    out.push_str(&format!(
        "\n{}–{} (id, file):\n",
        offset + 1,
        offset + shown.len()
    ));
    let mut last = None;
    for one in &shown {
        if last != Some(&one.within) {
            out.push_str(&format!("[{}]\n", place(&one.within)));
            last = Some(&one.within);
        }
        out.push_str(&format!(
            "{} {}{}\n",
            one.file.id,
            one.file.name,
            size_of(one.file.size)
        ));
    }
    if offset + shown.len() < wanted.len() {
        out.push_str(&format!("more: offset {}\n", offset + shown.len()));
    }
    out.push_str("See photos with look [ids], read a document with read. Bring one in with import_broll {url: https://drive.google.com/file/d/<id>/view}.");
    out
}

/// `id` brought down to a folder that goes once it's been looked at.
async fn fetched(app: &App, id: &str) -> Result<(tempfile::TempDir, std::path::PathBuf), String> {
    if id.len() < 10
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!("\"{id}\" isn't a file's id from the list"));
    }
    if drive_import::ranged::size_of(app, id)
        .await
        .is_some_and(|size| size > MOST_BYTES)
    {
        return Err("it's over 100 MB".to_owned());
    }
    let name = drive_import::name_of(app, id).await?;
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = drive_import::download(app, dir.path(), id, &name, "", None).await?;
    Ok((dir, path))
}

async fn photo(app: &App, id: &str) -> Vec<Content> {
    let seen = async {
        let (dir, path) = fetched(app, id).await?;
        blocking(move || {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let probed = edit_engine::media::probe(&path)?;
            if probed.kind != edit_core::MediaKind::Image {
                return Err(format!("{name} isn't a photo"));
            }
            let media: edit_core::Media = serde_json::from_value(serde_json::json!({
                "id": "look", "name": name, "path": path.to_string_lossy(), "kind": probed.kind,
                "duration": probed.duration, "width": probed.width, "height": probed.height,
            }))
            .map_err(|error| error.to_string())?;
            let still = edit_engine::render::media_still(&media, 0.0)?;
            let picture = crate::mcp::tools::look::picture(
                &edit_engine::render::downscale(&still, SIDE),
                format!("{name} · {}×{}", probed.width, probed.height),
            );
            drop(dir);
            picture
        })
        .await
    }
    .await;
    seen.unwrap_or_else(|why: String| text(format!("{id}: {why}")))
        .into_iter()
        .map(|one| match one {
            Content::Text(said) if !said.starts_with(id) => Content::Text(format!("{id} {said}")),
            other => other,
        })
        .collect()
}

pub async fn case_files(call: ToolCall) -> Answer {
    let app = &call.app;
    if let Some(look) = call.arg("look") {
        let ids = strings(Some(look), "")?;
        if ids.is_empty() || ids.len() > LOOKED_AT {
            return Err(format!("look takes 1 to {LOOKED_AT} photos' ids").into());
        }
        let mut out = Vec::new();
        for some in ids.chunks(4) {
            out.extend(
                join_all(some.iter().map(|id| photo(app, id)))
                    .await
                    .into_iter()
                    .flatten(),
            );
        }
        return Ok(out);
    }
    if let Some(id) = call.string("read") {
        let (dir, path) = fetched(app, id).await?;
        let said = blocking(move || {
            let said = crate::upload_words::words(&path);
            drop(dir);
            said
        })
        .await?;
        let count = said.chars().count();
        return Ok(text(if count > WORDS {
            format!(
                "{}\n… (cut at 60,000 characters of {count})",
                said.chars().take(WORDS).collect::<String>()
            )
        } else {
            said
        }));
    }
    let mut all = Vec::new();
    let mut failed = Vec::new();
    for folder in folders_of(app, &call.project).await? {
        match drive_import::everything_in(app, &folder).await {
            Ok(found) => all.extend(found),
            Err(why) => failed.push(format!("folder {folder}: {why}")),
        }
    }
    if all.is_empty() && !failed.is_empty() {
        return Err(failed.join("\n").into());
    }
    let offset = call
        .int("offset")
        .and_then(|offset| usize::try_from(offset).ok())
        .unwrap_or(0);
    let mut said = list(
        &all,
        call.string("kind"),
        call.string("query").unwrap_or_default(),
        offset,
    );
    for why in failed {
        said.push_str(&format!("\ncouldn't list {why}"));
    }
    Ok(text(said))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scripts_folders_are_found_once_each_in_its_links() {
        let script = r#"{"sourceUrl":"https://drive.google.com/drive/folders/1pOW4FsKZrZtdGy0?usp=sharing","note":"see https://drive.google.com/drive/u/0/folders/1SecondFolder99 and https://drive.google.com/drive/folders/1pOW4FsKZrZtdGy0","url":"https://drive.google.com/file/d/1NotAFolder000/view"}"#;
        assert_eq!(
            folders_named(script),
            ["1pOW4FsKZrZtdGy0", "1SecondFolder99"]
        );
    }

    #[test]
    fn the_list_is_what_the_script_left_by_folder() {
        let one = |id: &str, name: &str, within: &str, kind: &str| Found {
            file: drive_import::Listed {
                id: id.into(),
                name: name.into(),
                size: Some(2_500_000),
            },
            within: within.into(),
            kind: kind.into(),
        };
        let all = [
            one("v1", "Bodycam.mp4", "", "video/mp4"),
            one("s1", "Log.xlsx", "", "application/octet-stream"),
            one("p1", "0001.jpg", "Photos/Arrest", "image/jpeg"),
            one("p2", "0002.jpg", "Photos/Arrest", "image/jpeg"),
        ];
        let said = list(&all, None, "", 0);
        assert!(
            said.contains("- (top): 1 document\n- Photos/Arrest: 2 photos"),
            "{said}"
        );
        assert!(said.contains("p1 0001.jpg (2.5 MB)"), "{said}");
        assert!(!said.contains("Bodycam"), "{said}");
        assert!(list(&all, Some("recording"), "", 0).contains("Bodycam"));
        let arrest = list(&all, Some("photo"), "arrest 0002", 0);
        assert!(arrest.contains("p2") && !arrest.contains("p1 "), "{arrest}");
        assert!(list(&all, None, "", 1).contains("2–3"));
    }
}
