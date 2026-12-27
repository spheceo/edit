//! Where this computer's exports go, once someone has picked a folder
//! (export_folder.ts, `<home>/export-folder.json`). Until then nothing is
//! saved: exports use the suggested folder (~/Movies/Edit, or ~/Videos/Edit
//! where Movies isn't a folder) for the installed home, or a private exports
//! directory for a development or trial home. A later
//! export uses the saved folder. The old suggestion stays a place the storage
//! list may clean, so files written before the change aren't stranded.
//!
//!   GET  /api/exports/folder  {path, shown, chosen, suggested, suggestedShown, home}
//!   POST /api/exports/folder  {path} → the same, saved

use std::path::{Path, PathBuf};

use edit_core::Project;
use serde::Serialize;

use crate::export_capacity::THIS_MACHINE;
use crate::files::{expand_home, user_home, write_atomic};

const FILE: &str = "export-folder.json";

/// The folder future exports are written into, and whether anyone saved that choice.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExportFolder {
    /// Absolute folder: the suggestion when `chosen` is false.
    pub path: String,
    /// `path` with home as `~`.
    pub shown: String,
    pub chosen: bool,
    pub suggested: String,
    pub suggested_shown: String,
    /// This computer's home, so the picker can write other folders as `~/…`.
    pub home: String,
}

/// ~/Movies/Edit, or ~/Videos/Edit where Movies isn't a folder (paths.ts `defaultExportsDir`).
pub fn default_exports_dir() -> PathBuf {
    let home = user_home();
    let movies = home.join("Movies");
    if movies.is_dir() {
        movies.join("Edit")
    } else {
        home.join("Videos").join("Edit")
    }
}

/// An unset choice in a trial must never replace or reclaim a production export.
/// EDIT_HOME is intentionally ignored when identifying the installed home.
pub(crate) fn suggestion(home: &Path) -> PathBuf {
    if home == user_home().join(".edit") {
        default_exports_dir()
    } else {
        home.join("exports")
    }
}

/// `path` with the user's home as `~` (paths.ts `homePath`).
pub fn home_path(path: &Path) -> String {
    let home = user_home();
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy()),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// The folder as saved, not looked at.
pub fn saved_export_folder(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join(FILE)).ok()?;
    let saved: serde_json::Value = serde_json::from_str(&text).ok()?;
    saved
        .get("path")?
        .as_str()
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
}

/// Reads the choice. A missing file, bad JSON, or a folder that is gone counts as not chosen.
pub fn read_export_folder(home: &Path) -> ExportFolder {
    let suggested = suggestion(home);
    let saved = saved_export_folder(home)
        .map(PathBuf::from)
        // Keep a saved choice while its drive is silent. Redirecting an
        // export to a different disk could overwrite a file there.
        .filter(|path| path.is_symlink() || !crate::drives::answering(path) || path.is_dir());
    let chosen = saved.is_some();
    let path = saved.unwrap_or_else(|| suggested.clone());
    ExportFolder {
        shown: home_path(&path),
        path: path.to_string_lossy().into_owned(),
        chosen,
        suggested_shown: home_path(&suggested),
        suggested: suggested.to_string_lossy().into_owned(),
        home: user_home().to_string_lossy().into_owned(),
    }
}

/// The folder a new export is written into: the saved one, or the suggestion.
pub fn exports_dir(home: &Path) -> PathBuf {
    PathBuf::from(read_export_folder(home).path)
}

/// `<exports folder>/<name>.mp4`, the name kept to letters, digits, spaces, `-` and `_`.
pub fn default_export_path(home: &Path, project: &Project) -> PathBuf {
    let safe: String = project
        .name
        .chars()
        .map(|char| {
            if char.is_alphanumeric() || " -_".contains(char) {
                char
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe.trim();
    exports_dir(home).join(format!(
        "{}.mp4",
        if trimmed.is_empty() { "Edit" } else { trimmed }
    ))
}

/// The saved folder, the suggestion, and `<home>/exports`: the places Edit's exports may be (the storage list).
pub fn export_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![exports_dir(home), suggestion(home), home.join("exports")];
    roots.dedup();
    let mut out: Vec<PathBuf> = Vec::new();
    for root in roots {
        if crate::drives::answering(&root) && !out.contains(&root) {
            out.push(root);
        }
    }
    out
}

/// Remembers `given` as the exports folder. An existing folder is kept as its real path; one new folder is made
/// when its parent exists; the suggested folder is made even when its parents are missing.
pub fn save_export_folder(home: &Path, given: &str) -> Result<ExportFolder, String> {
    let expanded = expand_home(given.trim());
    if expanded.as_os_str().is_empty() || expanded == Path::new(".") {
        return Err("pick a folder".to_owned());
    }
    let path = expanded;
    crate::drives::require_blocking(&path)?;
    if !path.is_dir() {
        if path.exists() {
            return Err("that isn't a folder".to_owned());
        }
        if path == suggestion(home) {
            std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        } else {
            let above = path.parent().filter(|above| above.is_dir());
            if above.is_none() {
                return Err(format!("that folder isn't on {THIS_MACHINE}"));
            }
            std::fs::create_dir(&path).map_err(|error| error.to_string())?;
        }
    }
    if !path.is_dir() {
        return Err("that isn't a folder".to_owned());
    }
    let real = std::fs::canonicalize(&path).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(home).map_err(|error| error.to_string())?;
    remember(home, &real).map_err(|e| e.to_string())?;
    Ok(read_export_folder(home))
}

/// Keep the stable home-relative spelling so an unplugged drive never becomes a new export folder.
pub(crate) fn use_storage(home: &Path) -> std::io::Result<()> {
    remember(home, &home.join("exports"))
}

fn remember(home: &Path, real: &Path) -> std::io::Result<()> {
    let text = format!(
        "{}\n",
        serde_json::json!({ "path": real.to_string_lossy() })
    );
    write_atomic(&home.join(FILE), text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trial_never_defaults_to_the_installed_exports_or_sweeps_them() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        assert_eq!(
            suggestion(&user_home().join(".edit")),
            default_exports_dir()
        );
        assert_eq!(exports_dir(home), home.join("exports"));
        assert!(!export_roots(home).contains(&default_exports_dir()));
        assert_eq!(
            read_export_folder(home).suggested,
            home.join("exports").to_string_lossy()
        );
    }

    #[test]
    fn a_folder_is_saved_as_its_real_path_and_read_back() {
        let home = tempfile::tempdir().unwrap();
        let place = tempfile::tempdir().unwrap();
        assert!(!read_export_folder(home.path()).chosen);
        let new = place.path().join("Exports");
        let saved = save_export_folder(home.path(), &new.to_string_lossy()).unwrap();
        assert!(saved.chosen);
        assert_eq!(
            PathBuf::from(&saved.path),
            std::fs::canonicalize(&new).unwrap()
        );
        assert_eq!(
            exports_dir(home.path()),
            std::fs::canonicalize(&new).unwrap()
        );
        assert_eq!(
            save_export_folder(home.path(), "  ").unwrap_err(),
            "pick a folder"
        );
        let file = place.path().join("file.txt");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(
            save_export_folder(home.path(), &file.to_string_lossy()).unwrap_err(),
            "that isn't a folder"
        );
        let deep = place.path().join("no").join("such");
        assert_eq!(
            save_export_folder(home.path(), &deep.to_string_lossy()).unwrap_err(),
            format!("that folder isn't on {THIS_MACHINE}")
        );
        // A saved folder that's gone counts as not chosen.
        std::fs::remove_dir(&new).unwrap();
        assert!(!read_export_folder(home.path()).chosen);
    }

    #[test]
    fn names_are_kept_to_safe_characters() {
        let home = tempfile::tempdir().unwrap();
        let mut project = Project::new(
            "p1".to_owned(),
            "Café: night/2".to_owned(),
            edit_core::Settings::default(),
        );
        let path = default_export_path(home.path(), &project);
        assert_eq!(path.file_name().unwrap(), "Café_ night_2.mp4");
        project.name = "  ".to_owned();
        assert_eq!(
            default_export_path(home.path(), &project)
                .file_name()
                .unwrap(),
            "Edit.mp4"
        );
    }
}
