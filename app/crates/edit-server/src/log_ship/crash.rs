//! macOS's crash reports, as the team gets them. The folder they're in is every app's, and a report says much more
//! than what crashed: the program that started it, this computer's identifiers, when it woke, where each app is.
//! So only reports of Edit's own programs, by their exact names (`Editor-…` is someone else's), and of each only what
//! tells a crash apart (`remote_cli::crash_summary` reads it): the program and its version, the system's version, the
//! exception, each thread's frames and the names of the code they're in. A field not named here never leaves.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::diag;

/// Edit's programs, as macOS names a report: `<program>-2026-12-23-101500.ips`.
const PROGRAMS: [&str; 11] = [
    "Edit",
    "edit",
    "edit-window",
    "edit-server",
    "edit-cli",
    "edit-updater",
    "edit-ffmpeg",
    "edit-ffprobe",
    "edit-firecrawl",
    "edit-speech",
    "edit-webkit",
];
const BUNDLE: &str = "com.spheceo.edit";

/// Whether `file` is a crash report of one of Edit's programs. macOS's other kinds (`.diag`, `.spin`) are left alone:
/// they're words, not fields to choose from.
pub fn is_edits(file: &str) -> bool {
    static NAME: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"^(.+?)[-_]\d{4}-\d\d-\d\d-\d{6}(?:[._-][\w.-]*)?\.ips$").ok()
    });
    NAME.as_ref()
        .and_then(|name| name.captures(file))
        .and_then(|found| found.get(1))
        .is_some_and(|program| PROGRAMS.contains(&program.as_str()))
}

fn picked(from: &Value, names: &[&str]) -> Map<String, Value> {
    names
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), from.get(*name)?.clone())))
        .collect()
}

fn frames(from: &Value) -> Value {
    from.as_array()
        .into_iter()
        .flatten()
        .map(|frame| {
            Value::Object(picked(
                frame,
                &["imageIndex", "imageOffset", "symbol", "symbolLocation"],
            ))
        })
        .collect()
}

/// A report as it's sent: macOS's two parts (a line of JSON, then the rest), each with the fields above alone.
/// `None`: another app's, or not one this can read.
pub fn for_team(text: &str) -> Option<String> {
    let (head, body) = text.split_once('\n')?;
    let head: Value = serde_json::from_str(head).ok()?;
    let body: Value = serde_json::from_str(body).ok()?;
    let bundles = [
        head.get("bundleID"),
        body.pointer("/bundleInfo/CFBundleIdentifier"),
    ];
    if bundles
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|id| !id.is_empty() && id != BUNDLE && !id.starts_with("com.spheceo.edit."))
    {
        return None;
    }
    let program = body.get("procName").or_else(|| head.get("app_name"))?;
    if !PROGRAMS.contains(&program.as_str()?) {
        return None;
    }
    let shown = picked(
        &head,
        &[
            "app_name",
            "app_version",
            "build_version",
            "bug_type",
            "os_version",
            "timestamp",
        ],
    );
    let mut out = picked(
        &body,
        &[
            "procName",
            "cpuType",
            "osVersion",
            "faultingThread",
            "asi",
            "exceptionReason",
        ],
    );
    if let Some(system) = body.get("osVersion") {
        out.insert(
            "osVersion".to_owned(),
            Value::Object(picked(system, &["train", "build"])),
        );
    }
    if let Some(info) = body.get("bundleInfo") {
        out.insert(
            "bundleInfo".to_owned(),
            Value::Object(picked(
                info,
                &[
                    "CFBundleShortVersionString",
                    "CFBundleVersion",
                    "CFBundleIdentifier",
                ],
            )),
        );
    }
    if let Some(exception) = body.get("exception") {
        out.insert(
            "exception".to_owned(),
            Value::Object(picked(exception, &["type", "signal", "subtype", "codes"])),
        );
    }
    // Not `byProc`: what stopped it may be another app.
    if let Some(termination) = body.get("termination") {
        out.insert(
            "termination".to_owned(),
            Value::Object(picked(termination, &["namespace", "code", "indicator"])),
        );
    }
    if let Some(threads) = body.get("threads").and_then(Value::as_array) {
        let threads: Vec<Value> = threads
            .iter()
            .map(|thread| {
                let mut one = picked(thread, &["name", "queue", "triggered"]);
                one.insert(
                    "frames".to_owned(),
                    frames(thread.get("frames").unwrap_or(&Value::Null)),
                );
                Value::Object(one)
            })
            .collect();
        out.insert("threads".to_owned(), Value::Array(threads));
    }
    if let Some(last) = body.get("lastExceptionBacktrace") {
        out.insert("lastExceptionBacktrace".to_owned(), frames(last));
    }
    if let Some(images) = body.get("usedImages").and_then(Value::as_array) {
        let images: Vec<Value> = images.iter().map(image).collect();
        out.insert("usedImages".to_owned(), Value::Array(images));
    }
    Some(format!(
        "{}\n{}",
        diag::value_for_team(Value::Object(shown)),
        diag::value_for_team(Value::Object(out))
    ))
}

/// Code loaded in the program: its name, never where it is. Edit's own with its build's id, which finds its symbols.
fn image(from: &Value) -> Value {
    let text = |name: &str| {
        from.get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let name = text("name")
        .or_else(|| text("path"))
        .and_then(|name| name.rsplit('/').next())
        .unwrap_or("?");
    match text("uuid").filter(|_| PROGRAMS.contains(&name)) {
        Some(uuid) => json!({ "name": name, "uuid": uuid }),
        None => json!({ "name": name }),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A report as macOS writes one, with what it says of the computer around it.
    pub(crate) fn report(program: &str, bundle: &str) -> String {
        let head = json!({
            "app_name": program, "app_version": "1.0", "bundleID": bundle, "bug_type": "309",
            "os_version": "macOS 27.1 (26B1)", "timestamp": "2026-12-23 10:15:00.00 +0200",
            "incident_id": "INCIDENT-1", "name": program, "share_with_app_devs": 0,
        });
        let body = json!({
            "procName": program, "procPath": "/Users/josmith/Applications/Edit.app/Contents/MacOS/edit-window",
            "parentProc": "OtherParent", "responsibleProc": "OtherTerminal", "parentPid": 1,
            "crashReporterKey": "DEVICE-KEY", "sleepWakeUUID": "WAKE-ID", "bootSessionUUID": "BOOT-ID",
            "uptime": 5000, "wakeTime": 77, "procLaunch": "2026-12-23 08:00:00", "modelCode": "Mac16,1",
            "osVersion": { "train": "macOS 27.1", "build": "26B1", "releaseType": "User" },
            "bundleInfo": { "CFBundleIdentifier": bundle, "CFBundleVersion": "1" },
            "exception": { "type": "EXC_CRASH", "signal": "SIGABRT", "codes": "0x0, 0x0", "message": "SECRET-MESSAGE" },
            "termination": { "namespace": "SIGNAL", "code": 6, "indicator": "Abort trap: 6", "byProc": "OtherKiller", "byPid": 9 },
            "asi": { "libsystem_c.dylib": ["abort() called on /Users/josmith/Private/a.mp4"] },
            "faultingThread": 0,
            "threads": [{
                "id": 1, "triggered": true, "name": "main", "threadState": { "x": [{ "value": 1, "symbol": "REGISTER" }] },
                "frames": [
                    { "imageOffset": 1, "symbol": "_sigtramp", "imageIndex": 0 },
                    { "imageOffset": 2, "symbol": "edit_server::render", "imageIndex": 1, "sourceFile": "/Users/josmith/x.rs" },
                ],
            }],
            "usedImages": [
                { "name": "libsystem_platform.dylib", "path": "/usr/lib/system/libsystem_platform.dylib", "uuid": "SYSTEM-ID" },
                { "name": "edit-window", "path": "/Users/josmith/Applications/Edit.app/Contents/MacOS/edit-window", "uuid": "EDIT-ID" },
                { "path": "/Users/josmith/Library/Plugin/overlay.dylib" },
            ],
            "sharedCache": { "uuid": "CACHE-ID" }, "vmSummary": "VM", "trialInfo": { "deploymentId": "TRIAL-ID" },
        });
        format!("{head}\n{}", serde_json::to_string_pretty(&body).unwrap())
    }

    #[test]
    fn only_edits_programs_by_their_exact_names() {
        for file in [
            "edit-window-2026-12-23-101500.ips",
            "Edit-2026-12-23-101500.ips",
            "edit-2026-12-23-101500.000.ips",
            "edit-ffmpeg_2026-12-23-101500_mac.ips",
        ] {
            assert!(is_edits(file), "{file}");
        }
        for file in [
            "Editor-2026-12-23-101500.ips",
            "Editra-2026-12-23-101500.ips",
            "edit-photos-2026-12-23-101500.ips",
            "Edit Pro-2026-12-23-101500.ips",
            "Safari-2026-12-23-101500.ips",
            "edit-window.cpu_resource-2026-12-23-101500.diag",
            "edit.txt",
        ] {
            assert!(!is_edits(file), "{file}");
        }
    }

    #[test]
    fn a_report_keeps_what_crashed_and_nothing_of_the_computer() {
        let sent = for_team(&report("edit-window", BUNDLE)).unwrap();
        assert_eq!(
            crate::remote_cli::crash_summary(&sent).unwrap(),
            "EXC_CRASH SIGABRT; abort() called on [path].mp4; at edit_server::render in edit-window"
        );
        for kept in ["EDIT-ID", "macOS 27.1", "\"1.0\"", "overlay.dylib", "main"] {
            assert!(sent.contains(kept), "{kept}: {sent}");
        }
        for gone in [
            "Other",
            "DEVICE-KEY",
            "WAKE-ID",
            "BOOT-ID",
            "INCIDENT",
            "uptime",
            "wakeTime",
            "procLaunch",
            "Mac16",
            "SECRET-MESSAGE",
            "REGISTER",
            "SYSTEM-ID",
            "CACHE-ID",
            "TRIAL-ID",
            "josmith",
            "/usr/",
            "Private",
            "Library",
            "VM",
        ] {
            assert!(!sent.contains(gone), "{gone}: {sent}");
        }
        // Another app that happens to be called the same, and one that isn't a report.
        assert!(for_team(&report("Edit", "com.other.edit")).is_none());
        assert!(for_team(&report("Editor", "")).is_none());
        assert!(for_team("not a report").is_none());
    }
}
