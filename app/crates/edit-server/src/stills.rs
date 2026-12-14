//! Frames grabbed from a project's footage as image media (apps/server/src/stills.ts): a freeze, a cut-in's picture.
//! The file's name says where it's from, "<label> <time>s[ <x>-<y>-<w>x<h>] from <media>.png", so it travels with the
//! project without a field of its own: a clean of that footage then grabs it again from the cleaned copy and moves
//! its clips onto it (clean.rs). One grabbed before names said so has no `from`.

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use edit_core::Media;
use regex::Regex;

use crate::App;

/// A region of the frame, in the media's own pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Where a still is from, as its name says.
#[derive(Clone, Debug, PartialEq)]
pub struct StillSource {
    pub label: String,
    pub time: f64,
    pub crop: Option<Crop>,
    pub from: Option<String>,
}

static NAMED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^(.*) (\d+(?:\.\d+)?)s(?: (\d+)-(\d+)-(\d+)x(\d+))?(?: from ([A-Za-z0-9_-]+))?\.png$",
    )
    .ok()
});

/// Where the still named `name` is from; `None` when it isn't named as a grabbed still.
pub fn still_source(name: &str) -> Option<StillSource> {
    let found = NAMED.as_ref()?.captures(name)?;
    let text = |at: usize| found.get(at).map(|one| one.as_str());
    let number = |at: usize| text(at).and_then(|one| one.parse::<u32>().ok());
    let crop = match (number(3), number(4), number(5), number(6)) {
        (Some(x), Some(y), Some(width), Some(height)) => Some(Crop {
            x,
            y,
            width,
            height,
        }),
        _ => None,
    };
    Some(StillSource {
        label: text(1)?.to_owned(),
        time: text(2)?.parse().ok()?,
        crop,
        from: text(7).map(str::to_owned),
    })
}

/// A number as JavaScript's `toFixed(digits)` writes it: a half rounds away from zero, and no `-0`.
pub fn to_fixed(value: f64, digits: u32) -> String {
    let scale = 10_f64.powi(i32::try_from(digits).unwrap_or(0));
    let mut rounded = (value * scale).round() / scale;
    if rounded == 0.0 {
        rounded = 0.0;
    }
    format!("{rounded:.prec$}", prec = digits as usize)
}

/// A label as a file name takes it: letters, digits, spaces and hyphens, at most 60.
pub fn still_label(name: &str) -> String {
    let kept: String = name
        .chars()
        .map(|char| {
            if char.is_alphanumeric() || char == ' ' || char == '-' {
                char
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    kept.trim().to_owned()
}

/// Grabs `media`'s frame at `time` (s), or `crop` of it, into the project as image media (blocking); its id.
pub fn grab_still(
    app: &App,
    project: &str,
    media: &Media,
    time: f64,
    label: &str,
    crop: Option<Crop>,
    origin: &str,
) -> Result<String, String> {
    let dir = app.store.uploads_dir(project);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let at = format!("{label} {}s", to_fixed(time, 2));
    let out = dir.join(format!("{at} from {}.png", media.id));
    edit_engine::util::catch("saving a still", || {
        edit_engine::render::save_still(media, time, &out)
    })??;
    let mut saved = out.clone();
    if let Some(crop) = crop {
        saved = dir.join(format!(
            "{at} {}-{}-{}x{} from {}.png",
            crop.x, crop.y, crop.width, crop.height, media.id
        ));
        let argv: Vec<String> = vec![
            edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-y".into(),
            "-i".into(),
            out.to_string_lossy().into_owned(),
            "-vf".into(),
            format!("crop={}:{}:{}:{}", crop.width, crop.height, crop.x, crop.y),
            saved.to_string_lossy().into_owned(),
        ];
        let cropped = crate::process::run(&argv, Duration::from_secs(120));
        let _ = std::fs::remove_file(&out);
        match cropped {
            Ok(done) if done.status.success() => {}
            Ok(done) => {
                return Err(crate::process::last_line(
                    &done.stderr_text(),
                    "ffmpeg failed",
                ))
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let imported = crate::import::import_paths(
        app,
        project,
        &[saved.to_string_lossy().into_owned()],
        false,
        origin,
    )?;
    imported
        .added
        .first()
        .cloned()
        .ok_or_else(|| format!("couldn't import the frame: {}", imported.errors.join("; ")))
}

/// Whether a still's file is one grabbed from footage (its name says so).
pub fn is_grabbed(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(still_source)
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stills_say_where_they_are_from() {
        let found = still_source("Keri freeze 3694.70s 10-20-300x200 from m6.png").unwrap();
        assert_eq!(found.label, "Keri freeze");
        assert_eq!(found.time, 3694.7);
        assert_eq!(
            found.crop,
            Some(Crop {
                x: 10,
                y: 20,
                width: 300,
                height: 200
            })
        );
        assert_eq!(found.from.as_deref(), Some("m6"));
        let old = still_source("freeze 1.50s.png").unwrap();
        assert_eq!(old.from, None);
        assert_eq!(old.crop, None);
        assert!(still_source("photo.png").is_none());
    }

    #[test]
    fn labels_are_kept_to_safe_letters() {
        assert_eq!(still_label("  a/b: c-d "), "a_b_ c-d");
        assert_eq!(still_label(&"x".repeat(80)).len(), 60);
    }
}
