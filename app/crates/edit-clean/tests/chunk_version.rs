//! `CHUNK_VERSION` moves with the removal code (#72). A clean reuses a chunk when its fingerprint
//! matches, and the fingerprint knows the options and detections but not the code that turns them
//! into frames: through Dec 3-4 that code changed five times without a bump, and chunks a buggy
//! nightly made came back in later cleans. A golden picture would be the direct check, but the
//! frames differ in the last bit between Linux and macOS (their maths libraries, the GPU), so this
//! pins the code itself: what makes a chunk's frames (edit-clean's removal, the engine's chunk
//! encode), its comments, whitespace and tests left out. Changing it fails here until whoever changed it says
//! whether chunks may come out differently: bump `CHUNK_VERSION` if they may, and pin again either
//! way. The pin is a plain FNV-1a hash of the code, the same on every machine.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::string_slice)]

use std::path::Path;

use edit_clean::remove::plan::CHUNK_VERSION;

/// The version and the removal code it was pinned with.
const PINNED: (u32, &str) = (13, "0643fcd0881377f2");

/// What makes a chunk's frames: every source of edit-clean but detection, and the engine's chunk
/// making (`clean_chunk` onwards in its clean.rs; detection and planning come before it).
fn removal_code() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    let mut stack = vec![root.join("src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n != "detect.rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut out: Vec<(String, String)> = files
        .iter()
        .map(|path| (relative(root, path), std::fs::read_to_string(path).unwrap()))
        .collect();
    let engine = std::fs::read_to_string(root.join("../edit-engine/src/clean.rs")).unwrap();
    let from = engine
        .find("\nfn clean_chunk(")
        .expect("the engine's clean_chunk");
    out.push(("edit-engine/src/clean.rs".into(), engine[from..].to_owned()));
    out.push((
        "edit-engine/src/master_encode.rs".into(),
        std::fs::read_to_string(root.join("../edit-engine/src/master_encode.rs")).unwrap(),
    ));
    out
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

/// The code without its tests, comment lines or any whitespace (so `cargo fmt` reflowing it isn't a change).
fn normalized(text: &str) -> String {
    let code = text.split("#[cfg(test)]").next().unwrap_or("");
    code.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[test]
fn chunk_version_moves_with_the_removal_code() {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for (name, text) in removal_code() {
        hash = fnv1a(name.as_bytes(), hash);
        hash = fnv1a(normalized(&text).as_bytes(), hash);
    }
    let now = format!("{hash:016x}");
    assert!(
        PINNED == (CHUNK_VERSION, now.as_str()),
        "the removal code changed since CHUNK_VERSION {} was pinned. If a chunk's frames may come \
         out differently, bump CHUNK_VERSION in remove/plan.rs (every chunk is cleaned again); \
         either way set PINNED in tests/chunk_version.rs to ({CHUNK_VERSION}, \"{now}\").",
        PINNED.0
    );
}
