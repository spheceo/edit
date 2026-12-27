//! The web UI inside the binary (`embed-web`, MIGRATION.md S10): every file of the built UI (`apps/web/dist`, or
//! `EDIT_WEB_DIST`) as an `include_bytes!` in `$OUT_DIR/web.rs`, sorted by path for http/assets.rs to look up. Without
//! the feature the table is empty. Nightlies ship the UI separately and dev reads it from disk.
//! On Linux Btrfs, compress debug sections at the final link. This keeps line numbers in Rust backtraces
//! while avoiding hundreds of MB of writes per server or test binary on a copy-on-write filesystem.
//! For `just check-server`, also generate the combined test module list inside Cargo's build directory.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=EDIT_WEB_DIST");
    let Some(out) = std::env::var_os("OUT_DIR").map(PathBuf::from) else {
        fail("no OUT_DIR");
    };
    if std::env::var("PROFILE").as_deref() == Ok("debug")
        && std::env::var("TARGET").as_deref() == Ok("x86_64-unknown-linux-gnu")
        && std::env::var("HOST").as_deref() == Ok("x86_64-unknown-linux-gnu")
        && std::process::Command::new("stat")
            .args(["-f", "-c", "%T", "."])
            .current_dir(&out)
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout == b"btrfs\n")
    {
        println!("cargo:rustc-link-arg=-Wl,--compress-debug-sections=zlib");
    }
    if std::env::var_os("CARGO_FEATURE_CI_SUITES").is_some() {
        if let Err(error) = test_modules(&out) {
            fail(&format!("listing the server integration tests: {error}"));
        }
    }
    let mut table = String::from("&[\n");
    if std::env::var_os("CARGO_FEATURE_EMBED_WEB").is_some() {
        let dist = match std::env::var_os("EDIT_WEB_DIST") {
            Some(dist) if !dist.is_empty() => PathBuf::from(dist),
            _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/web/dist"),
        };
        let dist = dist.canonicalize().unwrap_or(dist);
        if !dist.join("index.html").is_file() {
            fail(&format!(
                "embed-web: {} has no index.html; build the UI first (`just web`)",
                dist.display()
            ));
        }
        // A directory here is scanned whole: any file added, changed or removed builds the table again.
        println!("cargo:rerun-if-changed={}", dist.display());
        let mut files = Vec::new();
        walk(&dist, "", &mut files);
        files.sort();
        for (served, path) in files {
            let _ = writeln!(
                table,
                "    ({served:?}, include_bytes!({:?})),",
                path.to_string_lossy()
            );
        }
    }
    table.push(']');
    if let Err(error) = std::fs::write(out.join("web.rs"), table) {
        fail(&format!("writing web.rs: {error}"));
    }
}

// Cargo keeps discovering each tests/*.rs individually. The runner checks the combined program's
// cases against those targets, so a missing suite (including a new target in a subfolder) fails CI.
fn test_modules(out: &Path) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=tests");
    let mut modules = Vec::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "rs") {
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                fail(&format!("invalid test name: {}", path.display()));
            };
            modules.push(format!("#[path = {path:?}]\nmod {name};\n"));
        }
    }
    modules.sort();
    std::fs::write(out.join("ci_suites.rs"), modules.concat())
}

/// Every file under `dir` (hidden ones left out): its path as served (`assets/app-1.js`) and on disk.
fn walk(dir: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => fail(&format!("reading {}: {error}", dir.display())),
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let served = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        if path.is_dir() {
            walk(&path, &served, files);
        } else if path.is_file() {
            files.push((served, path));
        }
    }
}

fn fail(said: &str) -> ! {
    eprintln!("edit-server build: {said}");
    std::process::exit(1);
}
