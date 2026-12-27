//! Which files on this computer Edit's own agents may open by path (`import_media`, `look_at_media`) or write over
//! (`export`). Only calls from Edit's agents are held to it: a person's own terminal or coding agent, and Edit's own
//! imports (`import::import_paths`), aren't.
//!
//! An agent may read, without asking anyone:
//! - the project's media, at exactly the paths the project names, and anything in its own media folder
//! - the pictures its tools showed it (`cache/tool-pictures/<project>`), the before and after of its watermark previews
//!   (`cache/clean-preview/<project>`, #225), and the project's finished exports
//! - a file, or anything in a folder, whose path the person signed in here wrote to it in this chat, on this computer
//!   (quoted or not, with spaces, `~`, `\ `)
//! - another project's media, once they named that project the same way (its id, or its whole name)
//!
//! What the person gave is agent/typed.rs's record of it, never the chat's text: chats sync between people and
//! computers, and a path in one is no permission to read this computer's file.
//! Nothing they write opens the disk, their home folder, a hidden folder, macOS's Library or Edit's own data, even
//! inside a folder they gave.
//!
//! Every path is followed through its links first, and what's returned is the real file: callers open that one, never
//! the path the agent wrote. An agent can make links inside the effects folder it works in. (An export keeps the path
//! it was asked for: no agent can write links in the exports folders.)

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::agent::typed::{self, Named};
use crate::media::{is_image_path, is_media_path};
use crate::store::Store;
use crate::App;

/// Links followed in one path before it's taken as going round in circles.
const LINKS_MOST: usize = 40;
/// Paths looked for on the disk, at most, to work out what the person's words name.
const LOOKS_MOST: usize = 2000;

/// No file's name is longer (bytes): a longer reading of a line isn't looked for.
const NAME_MOST: usize = 255;

/// What an agent may do with a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Want {
    Read,
    /// An export's file: in Edit's exports folders, never over anything but this project's own export.
    Write,
}

/// The real file at each of `paths` when project `project`'s agent may have it, else what to tell the agent.
pub(crate) async fn allowed_each(
    app: &Arc<App>,
    project: &str,
    paths: Vec<String>,
    want: Want,
) -> Vec<Result<PathBuf, String>> {
    let said = if want == Want::Read {
        typed::here(app, project).await
    } else {
        Vec::new()
    };
    let many = paths.len();
    let (app, project) = (Arc::clone(app), project.to_owned());
    crate::spawn_blocking(move || {
        let known = Known::of(&app, &project, &said);
        paths
            .iter()
            .map(|path| match want {
                Want::Read => known.read(path),
                Want::Write => known.write(path),
            })
            .collect()
    })
    .await
    .unwrap_or_else(|_| vec![Err("Edit couldn't check that path: try again".to_owned()); many])
}

/// `allowed_each` for one path.
pub(crate) async fn allowed(
    app: &Arc<App>,
    project: &str,
    path: &str,
    want: Want,
) -> Result<PathBuf, String> {
    allowed_each(app, project, vec![path.to_owned()], want)
        .await
        .pop()
        .unwrap_or_else(|| Err(refused(path)))
}

fn refused(path: &str) -> String {
    format!(
        "{path} isn't one of this project's files or one the person gave you, so it can't be opened. Ask them to drop the file into the chat, or send its path in Edit on this computer. Remote messages cannot grant access to other local files. For a portion clean, use the file returned by preview_overlays in this same project."
    )
}

/// The disk said nothing in time, or no more than that the path isn't there.
fn silent(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::TimedOut
}

/// Where `path` really is, every link followed one at a time, so one leading to a drive that isn't answering is given
/// up on (drives.rs) rather than waited for.
pub(crate) fn real(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut done = PathBuf::new();
    let mut left: VecDeque<OsString> = VecDeque::new();
    let begin = |path: &Path, done: &mut PathBuf, left: &mut VecDeque<OsString>| {
        let mut names = Vec::new();
        for part in path.components() {
            match part {
                Component::Prefix(_) | Component::RootDir => done.push(part.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir | Component::Normal(_) => {
                    names.push(part.as_os_str().to_owned());
                }
            }
        }
        for name in names.into_iter().rev() {
            left.push_front(name);
        }
    };
    begin(path, &mut done, &mut left);
    let mut links = 0;
    while let Some(name) = left.pop_front() {
        if name == ".." {
            done.pop();
            continue;
        }
        let next = done.join(&name);
        let link = crate::drives::file_blocking(&next, |path| {
            if std::fs::symlink_metadata(path)?.is_symlink() {
                std::fs::read_link(path).map(Some)
            } else {
                Ok(None)
            }
        })?;
        match link {
            None => done = next,
            Some(to) => {
                links += 1;
                if links > LINKS_MOST {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                begin(&to, &mut done, &mut left);
            }
        }
    }
    // No links are left in it: this only spells it as the disk does (a Mac's doesn't mind capitals).
    crate::drives::file_blocking(&done, |path| path.canonicalize())
}

/// `real` for a path that may not be there yet: its deepest folder that is, followed, and the rest after it. A link
/// to nothing is refused.
fn real_or_new(path: &Path) -> io::Result<PathBuf> {
    match real(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let link = crate::drives::file_blocking(path, |path| {
                Ok(std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink()))
            })?;
            match (path.parent(), path.file_name()) {
                (Some(above), Some(name)) if !link => Ok(real_or_new(above)?.join(name)),
                _ => Err(error),
            }
        }
        found => found,
    }
}

/// A path with `.` and `..` taken out, without touching the disk.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// What one project's agent may have, looked up once for a call.
struct Known {
    /// The person's home folder, as `~` is read.
    tilde: PathBuf,
    /// It, followed.
    person: Option<PathBuf>,
    /// Edit's own data, followed: its folder, and where its media and cache really are.
    edits: Vec<PathBuf>,
    /// The project's media, as the project names it.
    media: Vec<PathBuf>,
    /// The effects folder, followed: the one place in the project's media folder an agent writes.
    workshop: Option<PathBuf>,
    /// Folders the project's agent reads in, followed.
    folders: Vec<PathBuf>,
    /// The project's finished exports.
    exports: Vec<PathBuf>,
    /// Edit's exports folders.
    export_folders: Vec<PathBuf>,
    /// The lines with a path in them the person typed here, newest first.
    said: Vec<String>,
    /// The media of the other projects they named.
    others: Vec<PathBuf>,
}

impl Known {
    fn of(app: &App, project: &str, said: &[Named]) -> Self {
        let store = &app.store;
        let home = store.home().to_path_buf();
        let media = store
            .get(project)
            .map(|live| paths_of(&live.project))
            .unwrap_or_default();
        let folders = [
            store.uploads_dir(project),
            store
                .cache_dir()
                .join(super::TOOL_PICTURES)
                .join(crate::agent::project_of(project)),
        ];
        let tilde = crate::files::user_home();
        Self {
            person: real(&tilde).ok(),
            tilde,
            edits: [home.clone(), home.join("media"), store.cache_dir()]
                .iter()
                .filter_map(|path| real(path).ok())
                .collect(),
            media,
            workshop: real(&crate::effects::root(store, project)).ok(),
            folders: folders
                .iter()
                .filter_map(|path| real_or_new(path).ok())
                .chain(store.clean_previews(project))
                .collect(),
            exports: app
                .exports
                .list(&home, project)
                .into_iter()
                .map(|(record, _)| PathBuf::from(record.path))
                .collect(),
            export_folders: vec![
                crate::export_folder::exports_dir(&home),
                home.join("exports"),
            ],
            others: named_media(store, project, said),
            said: said.iter().flat_map(|one| one.lines.clone()).collect(),
        }
    }

    fn read(&self, given: &str) -> Result<PathBuf, String> {
        let path = expand(&self.tilde, given.trim());
        let found = match real(&path) {
            Ok(found) => found,
            Err(error) if silent(&error) => return Err(error.to_string()),
            Err(_) => {
                // Not there: said plainly only of the project's own, so an agent can't learn what else is on the disk.
                let own = self.media.contains(&path)
                    || self.exports.contains(&path)
                    || real_or_new(&path).is_ok_and(|path| within(&path, &self.folders));
                return Err(if own {
                    format!("no file at {}", path.display())
                } else {
                    refused(given)
                });
            }
        };
        if within(&found, &self.folders)
            || self.has(&self.media, &path, &found)
            || self.has(&self.exports, &path, &found)
            || self.has(&self.others, &path, &found)
            || self.given(&found)
        {
            Ok(found)
        } else {
            Err(refused(given))
        }
    }

    /// Whether `path` (really `found`) is one of `list`. A path in the effects folder is the agent's to change, so a
    /// link there counts for nothing: what it leads to has to be allowed itself.
    fn has(&self, list: &[PathBuf], path: &Path, found: &Path) -> bool {
        let ours = |one: &Path| {
            real_or_new(one.parent().unwrap_or(one)).is_ok_and(|above| {
                self.workshop
                    .as_ref()
                    .is_some_and(|workshop| above.starts_with(workshop))
            })
        };
        list.iter().any(|one| {
            (one == path
                || (one.file_name() == found.file_name() || one.file_name() == path.file_name())
                    && real(one).is_ok_and(|one| one == found))
                && !ours(one)
        })
    }

    /// Whether the person's words give `found`: it, or a folder it's in.
    fn given(&self, found: &Path) -> bool {
        if self.never(found) {
            return false;
        }
        let mut looks = Looks::default();
        self.said.iter().any(|line| {
            mentions(line).iter().any(|mention| {
                looks
                    .first(&self.tilde, mention)
                    .is_some_and(|(named, folder)| {
                        if folder {
                            !self.never(&named)
                                && !self
                                    .person
                                    .as_ref()
                                    .is_some_and(|home| home.starts_with(&named))
                                && found.starts_with(&named)
                        } else {
                            named == found
                        }
                    })
            })
        })
    }

    /// What nothing the person writes opens: Edit's own data, anything hidden, macOS's Library, the system's own.
    fn never(&self, path: &Path) -> bool {
        if within(path, &self.edits)
            || path.parent().is_none()
            || ["/proc", "/sys", "/dev"]
                .iter()
                .any(|system| path.starts_with(system))
        {
            return true;
        }
        let below = self
            .person
            .as_ref()
            .and_then(|home| path.strip_prefix(home).ok());
        // Google Drive and iCloud Drive keep the person's files in the Library.
        let synced = below.is_some_and(|below| {
            below.starts_with("Library/CloudStorage")
                || below.starts_with("Library/Mobile Documents")
        });
        let library =
            cfg!(target_os = "macos") && below.is_some_and(|below| below.starts_with("Library"));
        library && !synced
            || below.unwrap_or(path).components().any(|part| {
                let name = part.as_os_str().to_string_lossy();
                name.starts_with('.') && !(synced && name == ".shortcut-targets-by-id")
            })
    }

    fn write(&self, given: &str) -> Result<PathBuf, String> {
        let folder = self
            .export_folders
            .first()
            .map(|folder| folder.display().to_string())
            .unwrap_or_default();
        let outside = || {
            format!("exports go in {folder}: give a file name there (or no path for the default)")
        };
        let path = normalize(&expand(&self.tilde, given.trim()));
        let (Some(above), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(outside());
        };
        let above = real_or_new(above).map_err(|error| {
            if silent(&error) {
                error.to_string()
            } else {
                outside()
            }
        })?;
        if !self
            .export_folders
            .iter()
            .filter_map(|folder| real_or_new(folder).ok())
            .any(|folder| above.starts_with(folder))
        {
            return Err(outside());
        }
        let file = above.join(name);
        let there =
            crate::drives::file_blocking(&file, |path| match std::fs::symlink_metadata(path) {
                Ok(meta) => Ok(Some(meta.is_file())),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            })
            .map_err(|error| error.to_string())?;
        let own = || {
            self.exports
                .iter()
                .any(|one| *one == file || *one == path || real(one).is_ok_and(|one| one == file))
        };
        match there {
            Some(plain) if !plain || !own() => Err(format!(
                "{} exists and isn't one of this project's exports: give another name",
                path.display()
            )),
            // As it was asked for, so its record and its place in the list keep the path the person knows.
            _ => Ok(path),
        }
    }
}

fn expand(tilde: &Path, path: &str) -> PathBuf {
    path.strip_prefix("~/")
        .map_or_else(|| PathBuf::from(path), |rest| tilde.join(rest))
}

fn within(path: &Path, folders: &[PathBuf]) -> bool {
    folders.iter().any(|folder| path.starts_with(folder))
}

/// A project's media files. Projects sync too: only pictures, footage and sound, so one naming a document of this
/// computer's doesn't open it.
fn paths_of(project: &edit_core::Project) -> Vec<PathBuf> {
    project
        .media
        .iter()
        .filter(|media| !media.path.is_empty())
        .map(|media| PathBuf::from(&media.path))
        .filter(|path| is_media_path(path) || is_image_path(path))
        .collect()
}

/// The media of the other projects the person named, of those they may still work on.
fn named_media(store: &Store, project: &str, said: &[Named]) -> Vec<PathBuf> {
    let mut ids: Vec<&String> = said.iter().flat_map(|one| &one.projects).collect();
    ids.sort();
    ids.dedup();
    ids.into_iter()
        .filter(|id| *id != project && store.unavailable(id).is_none())
        .filter_map(|id| store.get(id))
        .flat_map(|live| paths_of(&live.project))
        .collect()
}

/// Whether `line` has a path written in it.
pub(crate) fn names_a_path(line: &str) -> bool {
    !mentions(line).is_empty()
}

/// One path written in a line: what it may be, the longest first (a name can hold spaces, so where it ends is
/// whatever is on the disk), each with whether more of a path follows it.
type Mention = Vec<(String, bool)>;

/// The paths written in `line`.
fn mentions(line: &str) -> Vec<Mention> {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut starts: Vec<(usize, Option<char>)> = Vec::new();
    for (index, (at, c)) in chars.iter().enumerate() {
        let rest = line.get(*at..).unwrap_or("");
        if !(rest.starts_with("~/") || *c == '/' && !rest.starts_with("//")) {
            continue;
        }
        let before = index.checked_sub(1).and_then(|index| chars.get(index));
        let boundary = before.is_none_or(|(_, before)| {
            before.is_whitespace() || "\"'`“‘«([{<=,:;".contains(*before)
        });
        // An escaped space isn't the end of a name.
        let escaped = before.is_some_and(|(_, before)| before.is_whitespace())
            && index
                .checked_sub(2)
                .and_then(|index| chars.get(index))
                .is_some_and(|(_, before)| *before == '\\');
        if boundary && !escaped {
            let close = before.and_then(|(_, before)| match before {
                '"' | '\'' | '`' => Some(*before),
                '“' => Some('”'),
                '‘' => Some('’'),
                '«' => Some('»'),
                _ => None,
            });
            starts.push((*at, close));
        }
    }
    let mut out = Vec::new();
    for (at, close) in starts {
        let rest = line.get(at..).unwrap_or("");
        let mut found: Mention = Vec::new();
        let mut add = |text: &str, more: bool| {
            if text.split('/').any(|name| name.len() > NAME_MOST) {
                return;
            }
            let plain = unescaped(text);
            if !found.iter().any(|(one, _)| one == text) {
                found.push((text.to_owned(), more));
            }
            if plain != text && !found.iter().any(|(one, _)| *one == plain) {
                found.push((plain, more));
            }
        };
        let closes: Vec<usize> = close
            .map(|close| rest.match_indices(close).map(|(at, _)| at).collect())
            .unwrap_or_default();
        if closes.is_empty() {
            let furthest = furthest_end(rest);
            let ends = std::iter::once(rest.len()).chain(
                rest.char_indices()
                    .rev()
                    .filter(|(_, c)| c.is_whitespace())
                    .map(|(at, _)| at),
            );
            for end in ends {
                let text = rest.get(..end).unwrap_or("").trim_end();
                let trimmed = text.trim_end_matches(|c: char| ".,;:!?)]}>\"'`”’»…".contains(c));
                // `add` would refuse both: passed over before the rest of the line is read, or a long line is read
                // again from each of its spaces (a 200 KB one took over 4 minutes in CI, Dec 25).
                if trimmed.len() > furthest {
                    continue;
                }
                let after = rest.get(end..).unwrap_or("");
                // More of the same path after it (`/a/My clips/b.mp4` cut at `/a/My`), not another one.
                let more = after
                    .split_whitespace()
                    .take_while(|word| !word.starts_with('/') && !word.starts_with("~/"))
                    .any(|word| word.contains('/') && !word.contains("://"));
                add(text, more);
                if trimmed != text {
                    add(trimmed, more);
                }
            }
        } else {
            for end in closes.into_iter().rev() {
                add(rest.get(..end).unwrap_or(""), false);
            }
        }
        out.push(found);
    }
    out
}

/// The furthest a reading of `rest` can end with no name in it longer than `NAME_MOST`: one that ends later has such a
/// name, and one that ends here or before hasn't.
fn furthest_end(rest: &str) -> usize {
    let mut start = 0;
    for name in rest.split('/') {
        if name.len() > NAME_MOST {
            return start + NAME_MOST;
        }
        start += name.len() + 1;
    }
    rest.len()
}

/// A path as a terminal writes it (`My\ clip.mp4`) without the backslashes.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    out
}

/// The disk looked at for what the person's words name, a bounded number of times, and never again on a drive that
/// didn't answer.
#[derive(Default)]
struct Looks {
    done: usize,
    silent: Vec<PathBuf>,
}

impl Looks {
    /// What a mention names: the longest of its readings that's on the disk, followed, and whether it's a folder.
    fn first(&mut self, tilde: &Path, mention: &Mention) -> Option<(PathBuf, bool)> {
        for (text, more) in mention {
            let path = expand(tilde, text);
            let drive = crate::drives::drive_of(&path);
            if self.done >= LOOKS_MOST
                || drive
                    .as_ref()
                    .is_some_and(|drive| self.silent.contains(drive))
            {
                return None;
            }
            self.done += 1;
            let found = real(&path).and_then(|path| {
                let folder = crate::drives::file_blocking(&path, |path| {
                    std::fs::metadata(path).map(|meta| meta.is_dir())
                })?;
                Ok((path, folder))
            });
            match found {
                // The path goes on past this folder to something that isn't there: the folder wasn't what they gave.
                Ok((_, true)) if *more => return None,
                Ok(found) => return Some(found),
                Err(error) if silent(&error) => {
                    self.silent.extend(drive);
                    return None;
                }
                Err(_) => {}
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
