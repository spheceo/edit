//! An archived project's files freed here, by the cleaner's own rules: footage only once R2 confirms a whole copy of
//! it, no upload waits on it and nothing reads it; its previews only while there's something to make them from again.
//! What another project uses, paid analysis, and any file outside Edit's folders stay. What isn't confirmed yet is
//! left for the hourly pass, which takes a settled project's copies.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use edit_core::{Media, MediaKind};

use super::{
    age_of, clean_on_table, confirm, is_partial, mtime, names_in, pending_uploads, text, used,
    Context, Limits, Pass, Report, DAY,
};
use crate::files::now_ms;
use crate::ledger::{self, Entry};

/// Whether `path` is a file of its own under one of `roots`, no link leading out of it.
fn inside(roots: &[PathBuf], path: &Path) -> bool {
    path.components().all(|part| part != Component::ParentDir)
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        && roots.iter().any(|root| {
            path.strip_prefix(root).is_ok_and(|relative| {
                matches!((root.canonicalize(), path.canonicalize()), (Ok(root), Ok(real)) if real == root.join(relative))
            })
        })
}

fn entry_of(path: &Path) -> Option<Entry> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let (file, disk) = ledger::file_id(&meta);
    Some(Entry {
        path: text(path),
        bytes: meta.len(),
        file,
        room: file,
        disk,
        kind: ledger::Kind::Original,
        at: mtime(&meta),
        project: None,
        evictable: true,
        owners: Vec::new(),
    })
}

/// The cloud's copy of the file `one` plays from here.
fn key_of(cache: &Path, one: &Media) -> Option<String> {
    let relative = Path::new(&one.path).strip_prefix(cache.join("cloud")).ok();
    relative
        .and_then(Path::to_str)
        .map(|relative| format!("edit/{relative}"))
        .or_else(|| Some(one.cloud.as_ref()?.original.clone()))
        .filter(|key| key.starts_with("edit/originals/") && crate::cloud::valid_key(key))
}

/// Frees `media`, project `id`'s, but for the files `elsewhere` (another project's still in use) and those of any
/// project not in `archived`. Bytes freed (blocking).
pub(crate) fn free(
    app: &crate::App,
    id: &str,
    media: &[Media],
    elsewhere: &HashSet<String>,
    archived: &HashSet<String>,
) -> u64 {
    let ctx = Context {
        home: app.store.home().to_path_buf(),
        cache: app.store.cache_dir(),
        ..Context::default()
    };
    let cleaner = &app.platform.cleaner;
    let _lane = cleaner.lane.lock();
    // Either unreadable, any file here may be the only copy or another project's.
    let Some(pending) = pending_uploads(&ctx.home) else {
        return 0;
    };
    let Some(used) = used(&ctx.home, &ctx.cache, Some(&pending)) else {
        return 0;
    };
    let others = |owners: Option<&HashSet<String>>| {
        owners.is_some_and(|owners| {
            owners
                .iter()
                .any(|owner| owner != id && !archived.contains(owner))
        })
    };
    let roots = [
        ctx.cache.clone(),
        ctx.home.join("media"),
        ctx.home.join("uploads"),
    ];
    let going = app.cloud_media.uploads_now();
    // Each file here, the folder its previews are in (named from the file, so before it goes) and its cloud copy.
    let mut files = Vec::new();
    for one in media {
        let path = Path::new(&one.path);
        if one.kind == MediaKind::Image
            || elsewhere.contains(&one.path)
            || others(used.path_projects.get(&one.path))
            || !inside(&roots, path)
        {
            continue;
        }
        let dir = app.media.media_dir(&one.path);
        let waited = pending
            .iter()
            .map(String::as_str)
            .chain(going.iter().map(|(file, ..)| file.as_str()))
            .any(|waited| waited == one.path || Path::new(waited).starts_with(&dir));
        if waited {
            continue;
        }
        if let Some(entry) = entry_of(path) {
            files.push((entry, dir, key_of(&ctx.cache, one)));
        }
    }
    let limits = Limits {
        unused: true,
        ..Limits::default()
    };
    let mut pass = Pass {
        ctx: &ctx,
        app: Some(app),
        checks_left: confirm::MOST,
        confirm_elapsed: Duration::ZERO,
        scripts_using: std::cell::OnceCell::new(),
        ledger: &cleaner.ledger,
        limits: &limits,
        report: Report::default(),
        gone: HashSet::new(),
        gone_dirs: HashSet::new(),
        links: HashMap::new(),
        twins: cleaner.ledger.twins(),
        why: HashMap::new(),
    };
    let now = now_ms();
    let asks: Vec<(&Entry, String)> = files
        .iter()
        .filter_map(|(entry, _, key)| Some((entry, key.clone()?)))
        .collect();
    for some in asks.chunks(confirm::MOST) {
        pass.checks_left = confirm::MOST;
        pass.confirm_elapsed = Duration::ZERO;
        pass.confirm(some, now);
    }
    for (entry, key) in &asks {
        if pass.original_confirmed(key, entry.bytes) {
            pass.remove_original(entry, key);
        }
    }
    let cleaning = clean_on_table(&ctx.home);
    for (entry, dir, _) in &files {
        let folder = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");
        // Neither here nor confirmed: its previews may be all there is of it.
        let again = pass.gone.contains(&entry.path) || Path::new(&entry.path).is_file();
        if !again || !ledger::is_key_folder(folder) || others(used.key_projects.get(folder)) {
            continue;
        }
        for name in names_in(dir) {
            let path = dir.join(&name);
            if crate::cloud_media::kept_on_archive(&name)
                || (name == "clean-chunks" && cleaning)
                || (is_partial(&name) && age_of(&path, now) < DAY)
            {
                continue;
            }
            pass.remove(&path);
        }
    }
    let Pass {
        report,
        gone,
        gone_dirs,
        ..
    } = pass;
    cleaner.ledger.forget_many(
        gone.iter().map(String::as_str),
        gone_dirs.iter().map(String::as_str),
    );
    for path in gone {
        app.media.evicted(&path);
    }
    report.bytes
}
