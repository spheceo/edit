//! Edit's events as the command says them (events.ts `line`), and the desktop told how a wait ended (`notify`).

use crate::json::J;
use crate::table::chars;
use crate::words::clock;

/// An event as one line: `22:27:58 ERROR export  71-Year-Old…  disk full: …`.
pub fn line(event: &J) -> String {
    let project = event.get("project");
    let name = if project.is_null() {
        String::new()
    } else {
        let name = project.get("name").text();
        if chars(name) > 28 {
            format!("{}…", name.chars().take(27).collect::<String>())
        } else {
            name.to_owned()
        }
    };
    let severity = event.get("severity").text().to_uppercase();
    format!(
        "{} {:<5} {:<7} {:<28} {}",
        clock(event.get("at").num().unwrap_or(0.0)),
        severity,
        event.get("kind").text(),
        pad_chars(&name, 28),
        event.get("text").text()
    )
    .trim_end()
    .to_owned()
}

/// `text` padded to `width` characters (format's padding counts chars too; this keeps it explicit for names).
fn pad_chars(text: &str, width: usize) -> String {
    let count = chars(text);
    if count >= width {
        text.to_owned()
    } else {
        format!("{text}{}", " ".repeat(width - count))
    }
}

/// Whether a program is on PATH.
pub fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// A desktop notification, as far as this machine has one: macOS's (osascript), Linux's notify-send where it's
/// installed; nothing elsewhere. Never waits on it, never fails.
pub fn notify(title: &str, body: &str) {
    let clean = |text: &str| {
        text.replace(['"', '\\'], "'")
            .chars()
            .take(240)
            .collect::<String>()
    };
    let command: Option<Vec<String>> = if cfg!(target_os = "macos") {
        Some(vec![
            "/usr/bin/osascript".to_owned(),
            "-e".to_owned(),
            format!(
                "display notification \"{}\" with title \"{}\"",
                clean(body),
                clean(title)
            ),
        ])
    } else if cfg!(target_os = "linux") && which("notify-send") {
        Some(vec![
            "notify-send".to_owned(),
            "--app-name=Edit".to_owned(),
            title.to_owned(),
            body.to_owned(),
        ])
    } else {
        None
    };
    if let Some((program, args)) = command.as_deref().and_then(<[String]>::split_first) {
        let _ = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj;

    #[test]
    fn an_event_is_one_aligned_line() {
        let event = obj! { "at" => 0.0, "severity" => "error", "kind" => "export", "project" => obj! { "id" => "p1", "name" => "A very long project name that's past the column" }, "text" => "disk full" };
        let said = line(&event);
        assert!(
            said.ends_with(" ERROR export  A very long project name th… disk full"),
            "{said}"
        );
        let quiet = obj! { "at" => 0.0, "severity" => "info", "kind" => "server", "project" => J::Null, "text" => "" };
        assert!(line(&quiet).ends_with("INFO  server"));
    }
}
