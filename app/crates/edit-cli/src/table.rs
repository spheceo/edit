//! The plain aligned table every listing prints (cli_client.ts `table`): headed by its columns' names, a row a
//! line of the terminal, whatever its width; whole lines in a pipe, for a script to read. Widths count characters.

use crate::json::J;

/// A column `fit` may cut is cut below this only once every column `drop` names is gone: a name still reads here.
const READABLE: usize = 16;

/// No width: a pipe or a file.
pub const ANY: usize = usize::MAX;

/// The terminal's width when stdout is one; `ANY` for a pipe or a file.
pub fn width() -> usize {
    terminal_columns(libc::STDOUT_FILENO).unwrap_or(ANY)
}

/// The columns of the terminal on `fd`, when it is one.
pub fn terminal_columns(fd: i32) -> Option<usize> {
    // SAFETY: isatty and TIOCGWINSZ only read the descriptor's state into `size`, which lives for the call.
    unsafe {
        if libc::isatty(fd) != 1 {
            return None;
        }
        let mut size: libc::winsize = std::mem::zeroed();
        if libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) == 0 && size.ws_col > 0 {
            Some(usize::from(size.ws_col))
        } else {
            None
        }
    }
}

/// Characters in `text`.
pub fn chars(text: &str) -> usize {
    text.chars().count()
}

/// `text` in at most `most` characters, cut with "…".
pub fn clip(text: &str, most: usize) -> String {
    let count = chars(text);
    if count <= most {
        text.to_owned()
    } else if most <= 1 {
        text.chars().take(most).collect()
    } else {
        let mut out: String = text.chars().take(most - 1).collect();
        out.push('…');
        out
    }
}

/// `text` in at most `most` characters, cut in the middle with "…" (its start and end kept).
pub fn clip_middle(text: &str, most: usize) -> String {
    let count = chars(text);
    if count <= most || most <= 1 {
        return clip(text, most);
    }
    let end = (most - 1) / 2;
    let start = most - 1 - end;
    let head: String = text.chars().take(start).collect();
    let tail: String = text.chars().skip(count - end).collect();
    format!("{head}…{tail}")
}

fn pad_end(text: &str, width: usize) -> String {
    let count = chars(text);
    if count >= width {
        text.to_owned()
    } else {
        format!("{text}{}", " ".repeat(width - count))
    }
}

/// How a table fits its room: the columns that may be cut, those left out first, those cut in the middle.
#[derive(Clone, Copy, Debug)]
pub struct Fit<'a> {
    pub fit: &'a [&'a str],
    pub room: usize,
    pub drop: &'a [&'a str],
    pub middle: &'a [&'a str],
}

impl Default for Fit<'_> {
    fn default() -> Self {
        Fit {
            fit: &[],
            room: width(),
            drop: &[],
            middle: &[],
        }
    }
}

impl<'a> Fit<'a> {
    /// These columns may be cut, in the terminal's width.
    pub fn cut(fit: &'a [&'a str]) -> Self {
        Fit {
            fit,
            ..Fit::default()
        }
    }
}

/// `rows` as a table of `columns`, in the terminal's width, nothing cut.
pub fn table(rows: &[J], columns: &[&str]) -> String {
    table_fit(rows, columns, Fit::default())
}

/// `rows` (objects) as an aligned plain table of `columns` (each row's value under that key), headed by the
/// columns' names, each row one line of `room`. `fit`: the columns that may be cut (with "…"), the widest first,
/// so they end up alike: first to READABLE, then, once the columns `drop` names (the least worth keeping first) are
/// gone, to their name's width or 8. A column `drop` names is left out when it's empty in every row, at any width.
/// `middle`: the columns cut in the middle, not at the end. A cell's line breaks become spaces.
pub fn table_fit(rows: &[J], columns: &[&str], how: Fit<'_>) -> String {
    let flatten = !(how.fit.is_empty() && how.drop.is_empty());
    let flat = |value: &J| {
        let text = value.cell();
        if flatten && text.contains('\n') {
            flat_lines(&text)
        } else {
            text
        }
    };
    let mut shown: Vec<&str> = columns
        .iter()
        .copied()
        .filter(|column| {
            !how.drop.contains(column) || rows.iter().any(|row| !flat(row.get(column)).is_empty())
        })
        .collect();
    let cut_to =
        |names: &[&str], floor: &dyn Fn(&str) -> usize| -> (Vec<Vec<String>>, Vec<usize>, i128) {
            let mut lines: Vec<Vec<String>> =
                vec![names.iter().map(|name| (*name).to_owned()).collect()];
            lines.extend(
                rows.iter()
                    .map(|row| names.iter().map(|name| flat(row.get(name))).collect()),
            );
            let mut widths: Vec<usize> = (0..names.len())
                .map(|at| {
                    lines
                        .iter()
                        .map(|line| line.get(at).map_or(0, |cell| chars(cell)))
                        .max()
                        .unwrap_or(0)
                })
                .collect();
            let cut: Vec<usize> = how
                .fit
                .iter()
                .filter_map(|name| names.iter().position(|one| one == name))
                .collect();
            let total: i128 =
                widths.iter().map(|one| *one as i128).sum::<i128>() + 2 * (names.len() as i128 - 1);
            let mut over = if how.room == ANY {
                i128::MIN
            } else {
                total - how.room as i128
            };
            while over > 0 {
                let mut widest: Option<usize> = None;
                for &at in &cut {
                    let (Some(&now), Some(name)) = (widths.get(at), names.get(at)) else {
                        continue;
                    };
                    if now > floor(name)
                        && widest.is_none_or(|best| widths.get(best).is_some_and(|&was| now > was))
                    {
                        widest = Some(at);
                    }
                }
                let Some(at) = widest else { break };
                if let Some(one) = widths.get_mut(at) {
                    *one -= 1;
                }
                over -= 1;
            }
            (lines, widths, over)
        };
    let least = |name: &str| chars(name).max(8);
    for name in how.drop {
        if cut_to(&shown, &|one| READABLE.max(least(one))).2 <= 0 {
            break;
        }
        shown.retain(|one| one != name);
    }
    let (lines, widths, _) = cut_to(&shown, &least);
    lines
        .iter()
        .map(|line| {
            line.iter()
                .enumerate()
                .map(|(at, value)| {
                    let width = widths.get(at).copied().unwrap_or(0);
                    let middle = shown.get(at).is_some_and(|name| how.middle.contains(name));
                    pad_end(
                        &if middle {
                            clip_middle(value, width)
                        } else {
                            clip(value, width)
                        },
                        width,
                    )
                })
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Line breaks and the spaces around them as one space (`/\s*\n\s*/g`).
fn flat_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, part) in text.split('\n').enumerate() {
        let part = if at == 0 {
            part.trim_end()
        } else {
            part.trim()
        };
        if at > 0 {
            let trimmed_out = out.trim_end().len();
            out.truncate(trimmed_out);
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

/// A progress line on stderr (cli_client.ts `progress`): a bar redrawn in place on a terminal, a JSON line per
/// change (`{"progress":0.42,"on":"…"}`) for a script reading a pipe.
pub struct Progress {
    tty: Option<usize>,
    last: String,
    drawn: bool,
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

impl Progress {
    pub fn new() -> Self {
        Progress {
            tty: terminal_columns(libc::STDERR_FILENO),
            last: String::new(),
            drawn: false,
        }
    }

    /// Shows `share` (0–1, None when unknown) and what it's on.
    pub fn say(&mut self, share: Option<f64>, on: &str) {
        let part = share.map(|share| share.clamp(0.0, 1.0));
        let Some(columns) = self.tty else {
            let progress = part.map_or(J::Null, |part| {
                J::Num(crate::words::js_round(part * 1000.0) / 1000.0)
            });
            let line = crate::obj! { "progress" => progress, "on" => on }.compact();
            if line != self.last {
                crate::err(&line);
            }
            self.last = line;
            return;
        };
        let room = columns.saturating_sub(1).max(20);
        let bar = part.map_or_else(String::new, |part| {
            let filled = crate::words::js_round(part * 20.0) as usize;
            format!(
                "[{}{}] {:>3}%  ",
                "#".repeat(filled),
                "-".repeat(20usize.saturating_sub(filled)),
                crate::words::js_round(part * 100.0)
            )
        });
        crate::err_raw(&format!("\r\x1b[2K{}", clip(&format!("{bar}{on}"), room)));
        self.drawn = true;
    }

    /// Clears the line drawn.
    pub fn end(&mut self) {
        if self.drawn {
            crate::err_raw("\r\x1b[2K");
        }
        self.drawn = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj;

    #[test]
    fn aligns_and_drops_empty_columns() {
        let rows = vec![
            obj! { "id" => "abc", "name" => "First", "note" => "" },
            obj! { "id" => "de", "name" => "Second one", "note" => "" },
        ];
        let text = table_fit(
            &rows,
            &["id", "name", "note"],
            Fit {
                fit: &["name"],
                room: ANY,
                drop: &["note"],
                middle: &[],
            },
        );
        assert_eq!(text, "id   name\nabc  First\nde   Second one");
    }

    #[test]
    fn cuts_the_widest_fit_column_to_the_room() {
        let rows =
            vec![obj! { "id" => "abcde", "name" => "A rather long project name that goes on" }];
        let text = table_fit(
            &rows,
            &["id", "name"],
            Fit {
                fit: &["name"],
                room: 30,
                drop: &[],
                middle: &[],
            },
        );
        for line in text.lines() {
            assert!(chars(line) <= 30, "{line}");
        }
        assert!(text.contains('…'));
        assert_eq!(
            clip_middle("Siphesihle’s MacBook Air M4", 12),
            "Siphes…ir M4"
        );
    }
}
