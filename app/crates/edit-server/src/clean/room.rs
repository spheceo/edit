//! Admit all targets before detection starts, then recheck each once its
//! visible ranges are known. A resumed clean already has some chunk bytes.
use std::path::Path;
use std::sync::LazyLock;

use crate::failure::{Failure, Kind};
use regex::Regex;

use super::{
    chunk_dir_of, derived_of, ids_of, state_path_of, used_ranges, App, Media, Project, USED_MARGIN,
};

fn need(size: u64, duration: f64, used: &[[f64; 2]], held: u64, proxies: u64) -> u64 {
    let chunks = if used.is_empty() || duration <= 0.0 {
        size
    } else {
        let mut spans = used.to_vec();
        spans.sort_by(|[a, _], [b, _]| a.total_cmp(b));
        let mut reach = 0.0_f64;
        let mut played = 0.0;
        for [from, to] in spans {
            let start = (from - USED_MARGIN).max(reach);
            let end = (to + USED_MARGIN).min(duration);
            played += (end - start).max(0.);
            reach = reach.max(end);
        }
        (size as f64 * (played / duration).min(1.)).ceil() as u64
    };
    size.saturating_add(proxies)
        .saturating_add(chunks.saturating_sub(held))
}

fn held(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut newest = 0;
    let mut kept = 0_u64;
    for entry in entries.flatten() {
        let file = entry.file_name();
        let name = file.to_string_lossy();
        let Some(version) = name
            .strip_suffix(".mp4")
            .and_then(|s| s.strip_prefix("chunk-v"))
            .and_then(|s| s.split_once('-'))
            .and_then(|(n, _)| n.parse::<u64>().ok())
        else {
            continue;
        };
        if version > newest {
            newest = version;
            kept = 0;
        }
        if version == newest && !name.ends_with(".tmp.mp4") {
            if let Ok(meta) = entry.metadata() {
                kept = kept.saturating_add(meta.len());
            }
        }
    }
    kept
}

fn file(media: &Media, source: &Path, dir: &Path, used: &[[f64; 2]]) -> u64 {
    let local = source.metadata().ok().map(|meta| meta.len());
    let Some(size) = local.or_else(|| media.cloud.as_ref().map(|copy| copy.size)) else {
        return 0;
    };
    let bps = edit_engine::media::cloud_proxy_bitrate(media.width, media.height)
        + if media.has_audio { 160_000 } else { 0 };
    let proxies = (media.duration.clamp(0., 1200.) * bps as f64 / 8.).ceil() as u64;
    need(size, media.duration, used, held(dir), proxies).saturating_add(if local.is_none() {
        size
    } else {
        0
    })
}

pub(super) fn check(
    app: &App,
    media: &Media,
    src: &str,
    dir: &Path,
    used: &[[f64; 2]],
) -> Result<(), Failure> {
    crate::cache_cleanup::admit_job(
        app,
        &app.store.cache_dir(),
        file(media, Path::new(src), dir, used),
        "This clean",
        "clean again",
    )
}

pub(super) fn job<'a>(
    app: &App,
    project: &Project,
    targets: impl Iterator<Item = &'a Media>,
) -> Result<(), Failure> {
    let mut bytes = 0_u64;
    for original in targets {
        let src = state_path_of(app, original);
        let (dir, _) = chunk_dir_of(app, original, &src);
        let ids = ids_of(project, &original.id);
        let derived = derived_of(app, &project.id, project, &ids);
        let extra: Vec<_> = derived
            .made
            .iter()
            .map(|item| [item.start, item.end])
            .collect();
        let used = used_ranges(project, &original.id, &extra);
        bytes = bytes.saturating_add(file(original, Path::new(&src), &dir, &used));
    }
    crate::cache_cleanup::admit_job(
        app,
        &app.store.cache_dir(),
        bytes,
        "This clean",
        "clean again",
    )
}

/// Legacy errors from external tools and nested imports may carry only a message.
fn short_of(why: &str) -> u64 {
    static SHORT: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(\d+) MB (?:more needed|short\))").ok());
    static NEEDS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"needs about ([\d.]+) GB free and .* has ([\d.]+) GB").ok());
    let numbers = |pattern: &Option<Regex>| -> Option<Vec<f64>> {
        let found = pattern.as_ref()?.captures(why)?;
        let texts = found.iter().skip(1).flatten();
        Some(texts.filter_map(|one| one.as_str().parse().ok()).collect())
    };
    let bytes = match (numbers(&SHORT).as_deref(), numbers(&NEEDS).as_deref()) {
        (Some([short]), _) => short * 1e6,
        (_, Some([needs, has])) => (needs - has).max(0.0) * 1e9,
        _ => 0.0,
    };
    bytes as u64
}

/// A clean's failure for want of room, with how much its next try needs: it waits for that, since a try that can't end
/// joins the whole file again only to throw it away. `None` for any other failure.
pub(super) fn waits(app: &App, mut error: Failure) -> Option<Failure> {
    if crate::failure::surely(&error) != Some(Kind::Room) {
        return None;
    }
    if error.room_bytes == 0 {
        let short = short_of(&error.message);
        if short > 0 {
            error.room_bytes = crate::cache_cleanup::with_room_for(app, short);
        }
    }
    error.kind = Some(Kind::Room);
    Some(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_size_wins_over_the_display_message() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let error = Failure {
            message: "This clean needs about 3 GB free and this Mac has 2 GB.".into(),
            ..Failure::no_room(900_123_456)
        };
        assert_eq!(waits(&app, error.clone()), Some(error));
        assert!(waits(&app, Failure::new("cancelled")).is_none());
    }

    #[test]
    fn string_only_errors_still_wait_for_room() {
        assert_eq!(short_of("a.mp4 couldn't be imported: not enough disk space to keep the source and its working copy (at least 889 MB more needed for this file)"), 889_000_000);
        let line = |need, has| crate::export_bar::room_line("This clean", need, has, "clean again");
        assert_eq!(short_of(&line(12.5e9, 10.5e9)), 2_000_000_000);
        assert_eq!(short_of(&line(3.44e9, 3.40e9)), 40_000_000);
        assert_eq!(short_of("No space left on device"), 0);
    }

    #[test]
    fn room_counts_merged_played_margins_and_only_the_current_builds_finished_chunks() {
        const GB: u64 = 1_000_000_000;
        assert_eq!(
            need(10 * GB, 100., &[[10., 20.], [15., 30.]], 0, 0),
            12_400_000_000
        );
        assert_eq!(need(10 * GB, 100., &[], 4 * GB, GB), 17 * GB);
        let dir = tempfile::tempdir().unwrap();
        for file in [
            "chunk-v2-a.mp4",
            "chunk-v3-a.mp4",
            "chunk-v3-b.mp4",
            "chunk-v3-c.tmp.mp4",
            "other.mp4",
        ] {
            std::fs::write(dir.path().join(file), b"123").unwrap();
        }
        assert_eq!(held(dir.path()), 6);
    }
}
