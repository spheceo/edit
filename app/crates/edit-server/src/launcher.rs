//! `edit` as a command in this user's shells, and Edit in a Linux desktop's apps (host.ts `keepOnPath`,
//! linux_desktop.ts `keepLauncher`). A release's server does both quietly a few seconds after it starts (Edit.app
//! opened from Finder puts `edit` on PATH without anyone asking); `edit launcher` does them now and says what changed.
//!
//! The command is the slim `edit` this server ships with (`config::shipped`: beside it, or Edit.app's
//! `Contents/Resources/edit`). Its link goes in Homebrew's bin on a Mac that has one (the user's own to write: no
//! admin prompt), else `~/.local/bin`, which the interactive shell's rc file puts first on PATH: Arch and Omarchy
//! carry vi's `ex` as /usr/bin/edit, and a folder only appended left that one winning (#140). A link or a file named
//! `edit` that isn't an Edit's is never replaced.
//!
//! On Linux the desktop entry (`~/.local/share/applications/edit.desktop`, its icon beside) opens `edit app`, whose
//! window is Chrome's app window onto edit.localhost (Chrome names an app window's Wayland app ID by its host, so the
//! entry's StartupWMClass claims Edit's window and not other 127.0.0.1 pages). Its icon is the style picked in
//! Settings (app_icon.rs), named by its style (`~/.local/share/icons/edit-<style>.png`) so a desktop showing the
//! entry sees a new file when it's changed, not the same name with other pixels it may have kept.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{config, diag};

const MARK: &str = "# Edit's command (edit) on PATH";
/// Chrome's Wayland app ID for Edit's app window onto edit.localhost (its Default profile).
pub const WINDOW_APP_ID: &str = "chrome-edit.localhost__-Default";
/// Each style's desktop icon (scripts/icons.ts), in app_icon.rs `STYLES`' order.
static ICONS: [&[u8]; 4] = [
    include_bytes!("../../../assets/brand/linux/default.png"),
    include_bytes!("../../../assets/brand/linux/dark.png"),
    include_bytes!("../../../assets/brand/linux/light.png"),
    include_bytes!("../../../assets/brand/linux/colour-light.png"),
];

/// Whether this server keeps Edit on PATH and in the desktop's apps: a release's, on its own data (not a trial's).
fn keeps() -> bool {
    crate::update::release_build() && std::env::var("EDIT_TRIALS").as_deref() != Ok("1")
}

/// A release's server, on its own data (not a trial server's), keeps `edit` on PATH and in the desktop's apps.
pub fn start(home: &Path) {
    if !keeps() {
        return;
    }
    let home = home.to_path_buf();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let kept = tokio::task::spawn_blocking(move || keep(&home)).await;
        match kept {
            Ok(Ok(Some(did))) => diag::info("edit", &format!("the edit command: {did}")),
            Ok(Ok(None)) => {}
            Ok(Err(error)) => diag::warn(
                "edit",
                &format!("putting the edit command on PATH: {error}"),
            ),
            Err(error) => diag::warn(
                "edit",
                &format!("putting the edit command on PATH: {error}"),
            ),
        }
    });
}

/// The icon picked in Settings into the desktop's apps now (Linux; nothing elsewhere or in a source build).
pub fn show_icon(style: &'static str) {
    if !cfg!(target_os = "linux") || !keeps() {
        return;
    }
    let Some(program) = command() else { return };
    tokio::task::spawn_blocking(move || {
        if let Err(error) = keep_launcher(&program, style) {
            diag::warn(
                "app",
                &format!("Edit's icon in the desktop's apps: {error}"),
            );
        }
    });
}

/// Both, now, with `home`'s icon: what changed, or None when it was all so already.
pub fn keep(home: &Path) -> Result<Option<String>, String> {
    let program = command().ok_or("this Edit has no edit command beside it")?;
    if cfg!(target_os = "linux") {
        if let Err(error) = keep_launcher(&program, crate::app_icon::read(home)) {
            diag::warn(
                "app",
                &format!("adding Edit to the desktop's apps: {error}"),
            );
        }
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_owned());
    keep_on_path(
        &program,
        &path,
        &shell,
        &crate::files::user_home(),
        cfg!(target_os = "macos"),
    )
}

/// The `edit` this server ships with, resolved.
pub fn command() -> Option<PathBuf> {
    config::shipped("edit").and_then(|edit| std::fs::canonicalize(edit).ok())
}

/// Makes `program` the `edit` in this user's shells (host.ts `keepOnPath`). `path` is the login shell's PATH.
pub fn keep_on_path(
    program: &Path,
    path: &str,
    shell: &str,
    user_home: &Path,
    mac: bool,
) -> Result<Option<String>, String> {
    let on_path: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    if mac {
        for dir in ["/opt/homebrew/bin", "/usr/local/bin"].map(Path::new) {
            if dir.is_dir() && writable(dir) && link_into(dir, program) == Some(true) {
                return Ok(Some(format!("linked {}", dir.join("edit").display())));
            }
        }
    }
    let local = user_home.join(".local").join("bin");
    let mut done = Vec::new();
    // Against the folder as it really is, as `program` is: a home reached through a link (a Mac's /var/folders is
    // /private/var's, Fedora Atomic's /home is /var/home) never matched, so the program was "linked" over itself,
    // refused, and its PATH left as it was (Dec 15: the test below failed on every Mac).
    let real_local = std::fs::canonicalize(&local).unwrap_or_else(|_| local.clone());
    if program.parent() != Some(real_local.as_path()) {
        std::fs::create_dir_all(&local).map_err(|error| format!("{}: {error}", local.display()))?;
        match link_into(&local, program) {
            None => return Ok(None),
            Some(true) => done.push(format!("linked {}", local.join("edit").display())),
            Some(false) => {}
        }
    }
    // The first `edit` the shell finds (a link to nothing is passed over, as the shell does).
    let winner = on_path.iter().find_map(|dir| {
        let at = dir.join("edit");
        std::fs::canonicalize(&at).ok().map(|real| (at, real))
    });
    let shadowed = winner.as_ref().is_some_and(|(_, real)| real != program);
    if !on_path.contains(&local) || shadowed {
        let (file, line) = path_line(shell, &local, user_home, mac);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        match text.find(MARK) {
            None => {
                if let Some(dir) = file.parent() {
                    std::fs::create_dir_all(dir)
                        .map_err(|error| format!("{}: {error}", dir.display()))?;
                }
                let joined = if text.is_empty() || text.ends_with('\n') {
                    format!("{text}{line}")
                } else {
                    format!("{text}\n{line}")
                };
                std::fs::write(&file, joined)
                    .map_err(|error| format!("{}: {error}", file.display()))?;
                done.push(format!(
                    "put {} on PATH in {}",
                    local.display(),
                    file.display()
                ));
            }
            Some(at) => {
                // An older Edit's line (one that only added the folder when it was missing) is replaced by today's.
                let (before, block_on) = text.split_at(at);
                let mut lines = block_on.split_inclusive('\n');
                let block: String = lines.by_ref().take(2).collect();
                let after: String = lines.collect();
                let shown = if block.ends_with('\n') {
                    block.clone()
                } else {
                    format!("{block}\n")
                };
                if shown != line {
                    std::fs::write(&file, format!("{before}{line}{after}"))
                        .map_err(|error| format!("{}: {error}", file.display()))?;
                    done.push(format!(
                        "put {} first on PATH in {}",
                        local.display(),
                        file.display()
                    ));
                }
            }
        }
        if let Some((at, _)) = winner.filter(|_| shadowed) {
            done.push(format!(
                "{} still runs instead in this terminal; new shells put {} first, or run: export PATH=\"{}:$PATH\"",
                at.display(),
                local.display(),
                local.display()
            ));
        }
    }
    Ok((!done.is_empty()).then(|| done.join("; ")))
}

/// The interactive shell's rc file for `shell` and the guarded line putting `dir` first on PATH there.
pub fn path_line(shell: &str, dir: &Path, user_home: &Path, mac: bool) -> (PathBuf, String) {
    let shown = match dir.strip_prefix(user_home) {
        Ok(inside) if !inside.as_os_str().is_empty() => format!("$HOME/{}", inside.display()),
        _ => dir.display().to_string(),
    };
    let name = shell.rsplit('/').next().unwrap_or_default();
    if name == "fish" {
        return (
            user_home
                .join(".config")
                .join("fish")
                .join("conf.d")
                .join("edit.fish"),
            format!("{MARK}\nfish_add_path -gm \"{shown}\"\n"),
        );
    }
    let file = match name {
        "zsh" => user_home.join(".zshrc"),
        "bash" if mac => user_home.join(".bash_profile"),
        "bash" => user_home.join(".bashrc"),
        _ => user_home.join(".profile"),
    };
    (
        file,
        format!("{MARK}\ncase \"$PATH:\" in \"{shown}:\"*) ;; *) export PATH=\"{shown}:$PATH\" ;; esac\n"),
    )
}

/// Whether `<at>` may be replaced by a link to `program`: nothing there, an Edit's own link, or a link to nothing.
fn ours(at: &Path, program: &Path) -> bool {
    let Ok(stat) = std::fs::symlink_metadata(at) else {
        return true;
    };
    if !stat.file_type().is_symlink() {
        return false;
    }
    let Ok(target) = std::fs::read_link(at) else {
        return false;
    };
    target == program || target.ends_with("Contents/Resources/edit") || !at.exists()
}

/// `<dir>/edit` made a link to `program`: Some(true) linked now, Some(false) there already, None when it can't be.
fn link_into(dir: &Path, program: &Path) -> Option<bool> {
    let at = dir.join("edit");
    if !ours(&at, program) {
        return None;
    }
    if std::fs::canonicalize(&at).is_ok_and(|real| real == program) {
        return Some(false);
    }
    let temp = dir.join(format!(".edit.{}.link", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    #[cfg(unix)]
    let linked =
        std::os::unix::fs::symlink(program, &temp).and_then(|()| std::fs::rename(&temp, &at));
    #[cfg(not(unix))]
    let linked: std::io::Result<()> = Err(std::io::Error::other("no links here"));
    if linked.is_err() {
        let _ = std::fs::remove_file(&temp);
        return None;
    }
    Some(true)
}

fn writable(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: access only reads the NUL-terminated path we own.
        unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        false
    }
}

/// Puts Edit in this Linux desktop's apps (its entry and `style`'s icon), opening `program app`; written only when
/// changed, the other styles' icons (and the one before styles, `edit.png`) taken away once the entry has moved on.
pub fn keep_launcher(program: &Path, style: &str) -> Result<(), String> {
    let data = match std::env::var_os("XDG_DATA_HOME") {
        Some(given) if !given.is_empty() => PathBuf::from(given),
        _ => crate::files::user_home().join(".local").join("share"),
    };
    keep_launcher_in(&data, program, style)
}

/// `style` and its desktop icon (Default's for one that isn't a style).
fn icon_of(style: &str) -> (&'static str, &'static [u8]) {
    let mut all = crate::app_icon::STYLES.into_iter().zip(ICONS);
    let default = all
        .clone()
        .next()
        .unwrap_or((crate::app_icon::DEFAULT, &[]));
    all.find(|(one, _)| *one == style).unwrap_or(default)
}

fn keep_launcher_in(data: &Path, program: &Path, style: &str) -> Result<(), String> {
    let (style, bytes) = icon_of(style);
    let icons = data.join("icons");
    let icon = icons.join(format!("edit-{style}.png"));
    keep_file(&icon, bytes)?;
    keep_file(
        &data.join("applications").join("edit.desktop"),
        entry_text(program, &icon).as_bytes(),
    )?;
    for other in crate::app_icon::STYLES.iter().filter(|one| **one != style) {
        let _ = std::fs::remove_file(icons.join(format!("edit-{other}.png")));
    }
    let _ = std::fs::remove_file(icons.join("edit.png"));
    Ok(())
}

/// The desktop entry for `program`, opening Edit's window.
pub fn entry_text(program: &Path, icon: &Path) -> String {
    let program = program.display().to_string();
    let quoted = if program.contains(|one: char| one.is_whitespace() || "\"'\\$`".contains(one)) {
        let escaped: String = program
            .chars()
            .flat_map(|one| {
                let escape = "\"\\$`".contains(one).then_some('\\');
                escape.into_iter().chain(std::iter::once(one))
            })
            .collect();
        format!("\"{escaped}\"")
    } else {
        program
    };
    [
        "[Desktop Entry]".to_owned(),
        "Type=Application".to_owned(),
        "Name=Edit".to_owned(),
        "Comment=Scripts and edits, with the agent".to_owned(),
        format!("Exec={quoted} app"),
        format!("Icon={}", icon.display()),
        "Terminal=false".to_owned(),
        "Categories=AudioVideo;Video;AudioVideoEditing;".to_owned(),
        format!("StartupWMClass={WINDOW_APP_ID}"),
        "StartupNotify=true".to_owned(),
        String::new(),
    ]
    .join("\n")
}

/// Writes `bytes` to `path` unless they're there already (mode 644).
fn keep_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).is_ok_and(|now| now == bytes) {
        return Ok(());
    }
    let failed = |error: std::io::Error| format!("{}: {error}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let next = PathBuf::from(format!("{}.{}.next", path.display(), std::process::id()));
    std::fs::write(&next, bytes).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o644));
    }
    std::fs::rename(&next, path).map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_goes_first_on_path_once() {
        let home = tempfile::tempdir().unwrap();
        let user = home.path();
        let bin = user.join("release");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("edit");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        let program = std::fs::canonicalize(program).unwrap();
        let did = keep_on_path(&program, "/usr/bin", "/bin/bash", user, false)
            .unwrap()
            .unwrap();
        assert!(did.contains("linked"), "{did}");
        assert!(did.contains(".bashrc"), "{did}");
        let link = user.join(".local").join("bin").join("edit");
        assert_eq!(std::fs::canonicalize(&link).unwrap(), program);
        let rc = std::fs::read_to_string(user.join(".bashrc")).unwrap();
        assert!(
            rc.contains("export PATH=\"$HOME/.local/bin:$PATH\""),
            "{rc}"
        );
        // Again, with ~/.local/bin on PATH now: nothing to do.
        let path = format!("{}:/usr/bin", user.join(".local").join("bin").display());
        assert_eq!(
            keep_on_path(&program, &path, "/bin/bash", user, false).unwrap(),
            None
        );
        // An `edit` that isn't an Edit's is never replaced.
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "someone else's").unwrap();
        assert_eq!(
            keep_on_path(&program, &path, "/bin/bash", user, false).unwrap(),
            None
        );
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "someone else's");
    }

    #[test]
    fn an_older_line_is_replaced_by_todays() {
        let home = tempfile::tempdir().unwrap();
        let user = home.path();
        let (file, line) = path_line("/usr/bin/zsh", &user.join(".local/bin"), user, true);
        std::fs::write(
            &file,
            format!("alias x=y\n{MARK}\nexport PATH=\"$PATH:$HOME/.local/bin\"\nalias z=w\n"),
        )
        .unwrap();
        let program = user.join(".local").join("bin").join("edit");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, "").unwrap();
        let program = std::fs::canonicalize(program).unwrap();
        let did = keep_on_path(&program, "/usr/bin", "/usr/bin/zsh", user, false)
            .unwrap()
            .unwrap();
        assert!(did.contains("first on PATH"), "{did}");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("alias x=y\n{line}alias z=w\n")
        );
    }

    #[test]
    fn the_entry_shows_the_icon_picked_and_only_it() {
        let data = tempfile::tempdir().unwrap();
        let data = data.path();
        let program = Path::new("/usr/bin/edit");
        std::fs::create_dir_all(data.join("icons")).unwrap();
        std::fs::write(data.join("icons/edit.png"), "before styles").unwrap();
        keep_launcher_in(data, program, "default").unwrap();
        let entry = || std::fs::read_to_string(data.join("applications/edit.desktop")).unwrap();
        assert!(entry().contains("/icons/edit-default.png\n"), "{}", entry());
        assert!(!data.join("icons/edit.png").exists());
        keep_launcher_in(data, program, "colour-light").unwrap();
        assert!(
            entry().contains("/icons/edit-colour-light.png\n"),
            "{}",
            entry()
        );
        assert_eq!(
            std::fs::read(data.join("icons/edit-colour-light.png")).unwrap(),
            icon_of("colour-light").1
        );
        assert!(!data.join("icons/edit-default.png").exists());
    }

    #[test]
    fn the_desktop_entry_opens_the_window() {
        let entry = entry_text(
            Path::new("/home/a b/.local/bin/edit"),
            Path::new("/i/edit.png"),
        );
        assert!(
            entry.contains("Exec=\"/home/a b/.local/bin/edit\" app\n"),
            "{entry}"
        );
        assert!(entry.contains(&format!("StartupWMClass={WINDOW_APP_ID}")));
        assert!(entry_text(Path::new("/usr/bin/edit"), Path::new("/i.png"))
            .contains("Exec=/usr/bin/edit app\n"));
    }
}
