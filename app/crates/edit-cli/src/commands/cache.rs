//! `edit cache [clean]` (cli_cache.ts, #37): what the cache holds by area and by project, each project's state and
//! what keeps its copies here, through this machine's running server (cache_cleanup.ts has the rules):
//!
//!   edit cache                          the cache by area and by project, with why each project's copies are here
//!   edit cache clean                    the cleaner's pass now; what stayed, and why, when the disk is still short
//!   edit cache clean --project <id>     that project's copies let go now (never while it's open or working)
//!   edit cache clean --script <id>      that script's footage left to the cloud now (it comes back when needed)
//!   edit cache clean --older-than 7d    projects not opened here in 7 days let go as done ones, then the pass
//!
//! Kenobi, Dec 1: `edit cache clean` said "Cleaned 0 files: 0 B freed" with 48 GB cached at 98% disk, and nothing
//! said why; the person deleted 2 GB of originals by hand.

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::short_id;
use crate::table::{table, table_fit, width, Fit};
use crate::words::{ago_at, now_ms, size};
use crate::{obj, say, Fail, Res};

pub const USAGE: &str =
    "use edit cache, or edit cache clean [--project <id> | --script <id>] [--older-than 7d] [--need 20GB]";

/// A number and its unit (`7d`, `20GB`): the number, and the unit lowercased (None when there's none).
fn amount(text: &str, units: &[&str]) -> Option<(f64, Option<String>)> {
    let text = text.trim();
    let end = text
        .find(|one: char| !(one.is_ascii_digit() || one == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    let whole = number.split('.').collect::<Vec<_>>();
    let shaped = match whole.as_slice() {
        [digits] => !digits.is_empty(),
        [digits, fraction] => !digits.is_empty() && !fraction.is_empty(),
        _ => false,
    };
    if !shaped {
        return None;
    }
    let unit = unit.trim_start().to_lowercase();
    let value = number.parse::<f64>().ok()?;
    if unit.is_empty() {
        return Some((value, None));
    }
    units
        .contains(&unit.as_str())
        .then_some((value, Some(unit)))
}

/// `7d`, `36h`, `90m` (a bare number is days) as milliseconds; None when it isn't one.
pub fn duration(text: &str) -> Option<f64> {
    let (value, unit) = amount(text, &["d", "h", "m"])?;
    let ms = value
        * match unit.as_deref() {
            Some("h") => 3_600_000.0,
            Some("m") => 60_000.0,
            _ => 86_400_000.0,
        };
    (ms > 0.0).then_some(ms)
}

/// `20GB`, `500MB`, `1.5TB` (a bare number is GB) as bytes; None when it isn't one.
pub fn byte_size(text: &str) -> Option<f64> {
    let (value, unit) = amount(text, &["b", "kb", "mb", "gb", "tb"])?;
    let scale = match unit.as_deref() {
        Some("tb") => 1e12,
        Some("mb") => 1e6,
        Some("kb") => 1e3,
        Some("b") => 1.0,
        _ => 1e9,
    };
    (value > 0.0).then_some(value * scale)
}

fn num(value: &J) -> f64 {
    value.num().unwrap_or(0.0)
}

fn head(view: &J) -> String {
    format!(
        "The cache holds {} ({}) · {} free on its disk, Edit keeps {} free",
        size(num(view.get("bytes"))),
        view.get("dir").text(),
        size(num(view.get("free"))),
        size(num(view.get("keepFree")))
    )
}

/// The cache by area and by project.
pub fn view_text(view: &J, now: f64, room: usize) -> String {
    let areas: Vec<J> = view
        .get("areas")
        .arr()
        .iter()
        .filter(|one| num(one.get("bytes")) >= 1_000_000.0)
        .map(
            |one| obj! { "area" => one.get("area").clone(), "size" => size(num(one.get("bytes"))) },
        )
        .collect();
    let projects: Vec<J> = view
        .get("projects")
        .arr()
        .iter()
        .filter(|one| num(one.get("bytes")) >= 1_000_000.0)
        .map(|one| {
            let id = one.get("id").text();
            let opened = num(one.get("opened"));
            obj! {
                "project" => if id.is_empty() { "(none)".to_owned() } else { short_id(id) },
                "name" => if id.is_empty() { "no project here uses these".to_owned() } else { one.get("name").str().unwrap_or("").to_owned() },
                "size" => size(num(one.get("bytes"))),
                "copies" => size(num(one.get("copies"))),
                "state" => one.get("state").clone(),
                "opened" => if opened > 0.0 { ago_at(Some(opened), now) } else { String::new() },
                "why" => one.get("why").clone(),
            }
        })
        .collect();
    let areas = table(&areas, &["area", "size"]);
    let projects = table_fit(
        &projects,
        &[
            "project", "name", "size", "copies", "state", "opened", "why",
        ],
        Fit {
            fit: &["why", "name"],
            room,
            drop: &["copies", "opened", "state"],
            middle: &[],
        },
    );
    let projects = match scripts_text(view, now, room) {
        Some(scripts) => format!("{projects}\n\n{scripts}"),
        None => projects,
    };
    format!("{}\n\n{areas}\n\n{projects}\n\nedit cache clean frees what's safe now · --project <id> or --script <id> lets one go · --older-than 7d lets go what wasn't opened here in 7 days", head(view))
}

/// The footage each script holds here (its own folder, not the cache), and why it stays.
fn scripts_text(view: &J, now: f64, room: usize) -> Option<String> {
    let scripts: Vec<&J> = view
        .get("scripts")
        .arr()
        .iter()
        .filter(|one| num(one.get("bytes")) >= 1_000_000.0)
        .collect();
    if scripts.is_empty() {
        return None;
    }
    let total: f64 = scripts.iter().map(|one| num(one.get("bytes"))).sum();
    let rows: Vec<J> = scripts
        .iter()
        .map(|one| {
            obj! {
                "script" => one.get("short").clone(),
                "name" => one.get("name").clone(),
                "size" => size(num(one.get("bytes"))),
                "changed" => ago_at(Some(num(one.get("changed"))), now),
                "why" => one.get("why").clone(),
            }
        })
        .collect();
    let rows = table_fit(
        &rows,
        &["script", "name", "size", "changed", "why"],
        Fit {
            fit: &["why", "name"],
            room,
            drop: &["changed"],
            middle: &[],
        },
    );
    Some(format!("Scripts hold {} of footage\n{rows}", size(total)))
}

fn pad_end(text: &str, width: usize) -> String {
    format!("{text:<width$}")
}

/// What stayed, by what keeps it, when the disk is still short of what Edit keeps free: the reason a clean freed little.
pub fn kept_text(view: &J) -> Vec<String> {
    let mut by_why: Vec<(String, f64, usize)> = Vec::new();
    for one in view.get("projects").arr() {
        let copies = num(one.get("copies"));
        if copies < 1_000_000.0 {
            continue;
        }
        let why = one.get("why").text().to_owned();
        let counted = usize::from(!one.get("id").text().is_empty());
        match by_why.iter_mut().find(|kept| kept.0 == why) {
            Some(kept) => {
                kept.1 += copies;
                kept.2 += counted;
            }
            None => by_why.push((why, copies, counted)),
        }
    }
    by_why.sort_by(|a, b| b.1.total_cmp(&a.1));
    by_why
        .into_iter()
        .map(|(why, bytes, projects)| {
            format!(
                "  {} {why}{}",
                pad_end(&size(bytes), 8),
                if projects > 0 {
                    format!(
                        " ({projects} project{})",
                        if projects == 1 { "" } else { "s" }
                    )
                } else {
                    String::new()
                }
            )
        })
        .collect()
}

/// What of the projects let go stayed, by why, each with a file or two to look at (#71).
pub fn held_text(held: &[J]) -> Vec<String> {
    if held.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["What of the projects let go stays, and why:".to_owned()];
    for one in held {
        let files = num(one.get("files"));
        lines.push(format!(
            "  {:>4} file{} {} {}",
            J::number_text(files),
            if files == 1.0 { " " } else { "s" },
            pad_end(&size(num(one.get("bytes"))), 8),
            one.get("why").text()
        ));
        for path in one.get("examples").arr() {
            lines.push(format!("         {}", path.text()));
        }
    }
    lines
}

/// `edit status`'s line on what Edit holds here and the room left (#95), a warning once Edit holds more than its
/// disk has free, or the disk is short of what Edit keeps free.
pub fn cache_status_line(cache: &J) -> String {
    let areas: Vec<String> = cache
        .get("areas")
        .arr()
        .iter()
        .filter(|one| num(one.get("bytes")) >= 1e9)
        .map(|one| format!("{} {}", one.get("area").text(), size(num(one.get("bytes")))))
        .collect();
    let free = num(cache.get("free"));
    let keep = num(cache.get("keep_free"));
    let bytes = num(cache.get("bytes"));
    let held = format!(
        "Edit holds {} here{} · {} free on its disk",
        size(bytes),
        if areas.is_empty() {
            String::new()
        } else {
            format!(" ({})", areas.join(", "))
        },
        size(free)
    );
    if free < keep {
        return format!("CACHE: {held}, short of the {} Edit keeps free: edit cache says what each project keeps and why; edit cache clean frees what's safe now", size(keep));
    }
    if bytes > free {
        return format!("CACHE: {held}; Edit holds more than that: edit cache says what each project keeps and why; edit cache clean frees what's safe now");
    }
    held
}

/// What a clean did.
pub fn clean_text(done: &J, project: Option<&str>) -> String {
    let files = num(done.get("files"));
    let bytes = num(done.get("bytes"));
    // Bytes can be freed with no whole file gone: said as what was freed, never "0 files: 65 MB freed" (#177).
    let count = if files == 0.0 {
        if bytes == 0.0 {
            " nothing".to_owned()
        } else {
            String::new()
        }
    } else {
        format!(
            " {} file{}",
            J::number_text(files),
            if files == 1.0 { "" } else { "s" }
        )
    };
    let held_files = done.get("held").arr();
    let kept_said = match done.get("kept").str() {
        Some(kept) if held_files.is_empty() => format!("; {kept}"),
        _ => String::new(),
    };
    let freed = format!(
        "{}{count}{}{kept_said}",
        project.map_or_else(|| "Cleaned".to_owned(), |name| format!("{name}: let go of")),
        if files == 0.0 && bytes == 0.0 {
            String::new()
        } else {
            format!(": {} freed", size(bytes))
        }
    );
    let held = held_text(held_files);
    let view = done.get("view");
    let room = format!(
        "{} free on the cache's disk, Edit keeps {} free",
        size(num(view.get("free"))),
        size(num(view.get("keepFree")))
    );
    let leftover: Vec<&J> = view
        .get("projects")
        .arr()
        .iter()
        .filter(|one| {
            one.get("state").str() == Some("done") && num(one.get("copies")) >= 1_000_000.0
        })
        .collect();
    if num(view.get("free")) >= num(view.get("keepFree")) {
        if leftover.is_empty() && held.is_empty() {
            return format!(
                "{freed} · {room}{}",
                if bytes == 0.0 {
                    ": nothing needed to go, and projects in work keep their copies while there's room"
                } else {
                    ""
                }
            );
        }
        if !held.is_empty() {
            return [vec![format!("{freed} · {room}")], held]
                .concat()
                .join("\n");
        }
        // Done projects that survived a pass (#49): why they stayed.
        let held_bytes: f64 = leftover.iter().map(|one| num(one.get("copies"))).sum();
        return [format!("{freed} · {room}"), format!("{} of done projects ({}) still kept: originals stay until R2 confirms them at size, uploads land, or files age past the recent-write window (edit cache lists each; edit cache clean --project <id> retries one).", size(held_bytes), leftover.len())].join("\n");
    }
    let kept = kept_text(view);
    let mut lines = vec![format!("{freed} · {room}")];
    lines.extend(held);
    if !kept.is_empty() {
        lines.push("What's still here, and why:".to_owned());
        lines.extend(kept);
    }
    let scripts: f64 = view
        .get("scripts")
        .arr()
        .iter()
        .map(|one| num(one.get("bytes")))
        .sum();
    if scripts >= 1_000_000.0 {
        lines.push(format!(
            "  {} scripts' footage (edit cache says why each stays)",
            pad_end(&size(scripts), 8)
        ));
    }
    lines.push("edit cache shows each project · edit cache clean --project <id> or --script <id> lets one go now · --older-than 2d lets go what wasn't opened here in 2 days".to_owned());
    lines.join("\n")
}

/// `edit cache [clean …]`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        crate::out(USAGE);
        return Ok(());
    }
    let what = given.rest.first().map(String::as_str);
    let Some(what) = what else {
        given.check(&[], USAGE)?;
        // A read never starts Edit: with none running, said so, rather than counted without it.
        let dir = client
            .home_path()
            .join("cache")
            .to_string_lossy()
            .into_owned();
        match client.api("GET", "/api/host/cache", None).await {
            Ok(view) => say(given.json, &view, &view_text(&view, now_ms(), width())),
            Err(error) if error.message.contains("isn't running") => say(given.json, &obj! { "dir" => dir.as_str(), "running" => false }, &format!("Edit isn't running here: edit start, then edit cache shows what the cache ({dir}) holds and why")),
            Err(error) => return Err(error),
        }
        return Ok(());
    };
    if what != "clean" || given.rest.len() > 1 {
        return Err(Fail::new(USAGE));
    }
    given.check(&["project", "script", "older-than", "need"], USAGE)?;
    let older = given.get("older-than");
    let older_ms = match &older {
        None => None,
        Some(text) => Some(duration(text).ok_or_else(|| {
            Fail::new(format!(
                "--older-than takes a time like 7d, 36h or 90m, not \"{text}\""
            ))
        })?),
    };
    let need = given.get("need");
    let need_bytes = match &need {
        None => None,
        Some(text) => Some(byte_size(text).ok_or_else(|| {
            Fail::new(format!(
                "--need takes a size like 20GB, 500MB or 1.5TB, not \"{text}\""
            ))
        })?),
    };
    if given.has("script") && given.has("project") {
        return Err(Fail::new(USAGE));
    }
    // A script's id given as the project is the script when no video was made from it.
    let mut script = match given.get("script") {
        None => None,
        Some(query) => Some(client.resolve_script(&query).await?),
    };
    let project = match given.get("project") {
        None => None,
        Some(query) => match client.resolve_project(&query).await {
            Ok(project) => Some(project),
            Err(why) => {
                script = Some(client.resolve_script(&query).await.map_err(|_| why)?);
                None
            }
        },
    };
    let mut body = obj! {};
    let mut name = None;
    if let Some(project) = &project {
        body.set("project", J::from(project.id.as_str()));
        name = Some(project.name.clone());
    }
    if let Some(script) = &script {
        body.set("script", script.get("id").clone());
        name = Some(script.get("title").text().to_owned());
    }
    if let Some(ms) = older_ms {
        body.set("older_than_ms", J::Num(ms));
    }
    if let Some(bytes) = need_bytes {
        body.set("need_bytes", J::Num(bytes));
    }
    let done = client
        .api("POST", "/api/host/cache/clean", Some(&body))
        .await?;
    say(given.json, &done, &clean_text(&done, name.as_deref()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times_and_sizes() {
        assert_eq!(duration("7d"), Some(7.0 * 86_400_000.0));
        assert_eq!(duration("36h"), Some(36.0 * 3_600_000.0));
        assert_eq!(duration("2"), Some(2.0 * 86_400_000.0));
        assert_eq!(duration("0d"), None);
        assert_eq!(duration("7w"), None);
        assert_eq!(byte_size("20GB"), Some(20e9));
        assert_eq!(byte_size("1.5 tb"), Some(1.5e12));
        assert_eq!(byte_size("x"), None);
    }

    #[test]
    fn says_the_cache_and_a_clean() {
        let status = obj! { "bytes" => 50e9, "free" => 10e9, "keep_free" => 20e9, "areas" => J::Arr(vec![obj! { "area" => "media", "bytes" => 40e9 }]) };
        assert_eq!(cache_status_line(&status), "CACHE: Edit holds 50 GB here (media 40 GB) · 10 GB free on its disk, short of the 20 GB Edit keeps free: edit cache says what each project keeps and why; edit cache clean frees what's safe now");
        let view = obj! { "free" => 30e9, "keepFree" => 20e9, "projects" => J::Arr(Vec::new()) };
        let done = obj! { "files" => 0, "bytes" => 0, "kept" => J::Null, "view" => view };
        assert_eq!(clean_text(&done, None), "Cleaned nothing · 30 GB free on the cache's disk, Edit keeps 20 GB free: nothing needed to go, and projects in work keep their copies while there's room");
    }
}
