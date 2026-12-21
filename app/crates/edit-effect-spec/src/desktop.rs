//! Two legacy desktop renderers already position and separate windows using
//! actual media sizes and measured text. Keep that solver. Only a requested
//! pair with explicit layer order may opt out. Diagnose residual overlap in
//! the existing preview, after layout, in the renderer's own coordinates.
use crate::field::{file_name, is_media};
use serde_json::Value;

#[derive(Copy, Clone)]
pub(crate) enum Desktop {
    Seconds,
    Frames,
}

const PATCH: &str = "/* Edit: intentional window overlaps */";
const TEST: &str = "const ox = (p.w + q.w) / 2 + gap - Math.abs(p.cx - q.cx);";
const DONE: &str = "const laid = sized.map(";
const CHECK: &str = r#"
  for (const [a, p] of sized.entries()) {
    const first = p.spec.slot ?? "opening player";
    if (p.w > DW || p.h > DH)
      window.__edit?.problems?.push('Window ' + first + ' is larger than the desktop. Reduce width or shorten its text.');
    for (let b = a + 1; b < sized.length; b++) {
      const q = sized[b];
      if (p.spec.overlapWith?.includes(q.spec.slot) || q.spec.overlapWith?.includes(p.spec.slot)) continue;
      if (Math.abs(p.cx - q.cx) + 1 < (p.w + q.w) / 2 && Math.abs(p.cy - q.cy) + 1 < (p.h + q.h) / 2)
        window.__edit?.problems?.push('Windows ' + first + ' and ' + (q.spec.slot ?? 'opening player') + ' overlap. Reduce widths, move or remove a window.');
    }
  }
  "#;

impl Desktop {
    fn source(self) -> &'static str {
        match self {
            Self::Seconds => "given",
            Self::Frames => "g",
        }
    }

    pub(crate) fn detect(page: &str) -> Option<Self> {
        if ![
            TEST,
            DONE,
            "sized.forEach(keepInside)",
            "spec.z - laid[b].spec.z",
        ]
        .iter()
        .all(|key| page.matches(key).count() == 1)
        {
            return None;
        }
        [Self::Seconds, Self::Frames].into_iter().find(|d| {
            page.matches(&format!("z: {}.z ?? index,", d.source()))
                .count()
                == 1
        })
    }

    pub(crate) fn hint(self) -> String {
        let units = match self {
            Self::Seconds => "seconds. browser uses picture and url. lines_at in seconds",
            Self::Frames => "frames. browser uses page and url. line_at in frames. Up to six windows, width 0.12 to 0.6",
        };
        format!("windows.0.x and y are centre fractions of the desktop [0,1], width is a frame fraction. at in {units}. Append with windows.- and app (photo_viewer + picture, video_player + video, browser, notepad or dialog + lines). Auto-spaced unless overlapWith lists other zero-based indices and z sets layer (larger in front).")
    }

    // Add the opt-in rule once, only on the instance being composed. Existing
    // and imported scenes without a window edit keep their exact source bytes.
    pub(crate) fn enable(self, page: &mut String) {
        if page.contains(PATCH) {
            return;
        }
        let source = self.source();
        let z = format!("z: {source}.z ?? index,");
        *page = page.replacen(&z,&format!("{z} {PATCH} slot: index, overlapWith: {source}.overlapWith,"),1)
            .replacen(TEST,&format!("if (p.spec.overlapWith?.includes(q.spec.slot) || q.spec.overlapWith?.includes(p.spec.slot)) continue;\n        {TEST}"),1)
            .replacen(DONE,&format!("{CHECK}{DONE}"),1);
    }

    pub(crate) fn check(self, values: &Value) -> Result<(), String> {
        let frames = matches!(self, Self::Frames);
        let most = if frames { 6 } else { 32 };
        let windows = values
            .get("windows")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty() && a.len() <= most)
            .ok_or_else(|| format!("windows needs 1 to {most} entries"))?;
        let duration = values
            .get(if frames { "length" } else { "seconds" })
            .and_then(Value::as_f64);
        for (index, window) in windows.iter().enumerate() {
            let key = format!("windows.{index}");
            let Some(app) = window.get("app").and_then(Value::as_str) else {
                return Err(format!("{key}.app is required"));
            };
            let media = match app {
                "photo_viewer" => Some("picture"),
                "video_player" => Some("video"),
                "browser" => Some(if frames { "page" } else { "picture" }),
                "notepad" | "dialog" => None,
                "email" | "messenger" | "forum" if frames => None,
                _ => return Err(format!("{key}.app is unknown")),
            };
            if let Some(name) = media {
                if !window
                    .get(name)
                    .and_then(Value::as_str)
                    .is_some_and(|s| file_name(s) && is_media(s))
                {
                    return Err(format!("{key}.{name} needs a local media file"));
                }
            } else if !window
                .get("lines")
                .and_then(Value::as_array)
                .is_some_and(|lines| {
                    !lines.is_empty()
                        && lines
                            .iter()
                            .all(|l| l.as_str().is_some_and(|s| !s.trim().is_empty()))
                })
            {
                return Err(format!("{key}.lines needs a list of non-empty strings"));
            }
            let timed = |n: f64| {
                n >= 0. && (!frames || n.fract() == 0.) && duration.is_none_or(|limit| n < limit)
            };
            for (name, value) in window.as_object().ok_or("Expected a window")? {
                let number = value.as_f64();
                let ok = match name.as_str() {
                    "app" => true,
                    "picture" | "video" | "page" => Some(name.as_str()) == media,
                    "url" => app == "browser" && value.is_string(),
                    "label" => !frames && value.is_string(),
                    "scroll" => frames && app == "browser" && value.is_boolean(),
                    "lines" => media.is_none(),
                    "at" => number.is_some_and(timed),
                    "x" | "y" => number.is_some_and(|n| (0.0..=1.0).contains(&n)),
                    "width" if frames => number.is_some_and(|n| (0.12..=0.6).contains(&n)),
                    "width" => number.is_some_and(|n| (0.1..=1.0).contains(&n)),
                    "from" => number.is_some_and(|n| n >= 0.),
                    "speed" => number.is_some_and(|n| n > 0.),
                    "z" => value.is_i64(),
                    "overlapWith" => {
                        let z = window.get("z").and_then(Value::as_i64).ok_or_else(|| {
                            format!("{key}.overlapWith requires an explicit integer z")
                        })?;
                        let others = value
                            .as_array()
                            .ok_or_else(|| format!("{key}.overlapWith must list window indices"))?;
                        for other in others {
                            let (i,w) = other.as_u64().and_then(|i|usize::try_from(i).ok())
                                .filter(|i| *i!=index).and_then(|i|windows.get(i).map(|w|(i,w)))
                                .ok_or_else(||format!("{key}.overlapWith must list other windows by zero-based index"))?;
                            if w.get("z").and_then(Value::as_i64).unwrap_or(i as i64) == z {
                                return Err(format!(
                                    "{key}.z must differ from windows.{i}.z to overlap"
                                ));
                            }
                        }
                        true
                    }
                    n if n == if frames { "line_at" } else { "lines_at" } => {
                        value.as_array().is_some_and(|list| {
                            list.iter().all(|t| t.as_f64().is_some_and(timed))
                                && window
                                    .get("lines")
                                    .and_then(Value::as_array)
                                    .is_some_and(|lines| lines.len() == list.len())
                        })
                    }
                    _ => false,
                };
                if !ok {
                    return Err(format!(
                        "{key}.{name} is invalid for {app}. {}",
                        self.hint()
                    ));
                }
            }
        }
        Ok(())
    }
}
