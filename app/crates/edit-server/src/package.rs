//! Nightly programs are built once per set of native inputs. The build name and web UI travel
//! together in edit-ui (scripts/pack-web.ts), sealed inside Edit.app on a Mac. Read it before
//! serving, so an update waiting to restart cannot change the running server's version or UI.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use axum::body::Bytes;
use serde::Deserialize;

static PACKAGE: OnceLock<Package> = OnceLock::new();

struct Package {
    build: String,
    files: BTreeMap<String, Bytes>,
}

#[derive(Deserialize)]
struct Header {
    native: String,
    build: String,
    files: Vec<(String, usize)>,
}

fn parse(bytes: Bytes, native: &str) -> Option<Package> {
    let data = bytes.strip_prefix(b"#!/usr/bin/false\n")?;
    let end = data.iter().position(|&b| b == b'\n')?;
    let header: Header = serde_json::from_slice(data.get(..end)?).ok()?;
    let number = header.build.strip_prefix("nightly-")?;
    // Match pack-web.ts. Rust's integer parser alone also accepts a leading plus sign.
    if header.native != native || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse::<u64>().ok()?;
    let mut contents = bytes.slice(bytes.len() - data.len() + end + 1..);
    let mut files = BTreeMap::new();
    for (name, size) in header.files {
        if size > contents.len()
            || name.contains('\\')
            || name
                .split('/')
                .any(|part| part.is_empty() || part.starts_with('.'))
            || files.insert(name, contents.split_to(size)).is_some()
        {
            return None;
        }
    }
    if !contents.is_empty() || files.get("index.html")?.is_empty() {
        return None;
    }
    Some(Package {
        build: header.build,
        files,
    })
}

/// Called by both executables before handling commands or opening a window. Source and stable
/// builds never consult a file beside the executable, even if a previous nightly left one there.
pub fn load() -> Result<(), String> {
    let Some(native) = option_env!("EDIT_BUILD").and_then(|s| s.strip_prefix("packaged-")) else {
        return Ok(());
    };
    // A command-line update keeps the previous program as <name>.prev, with its matching UI.
    let previous =
        std::env::current_exe().is_ok_and(|exe| exe.extension().is_some_and(|ext| ext == "prev"));
    let path = crate::config::shipped(if previous { "edit-ui.prev" } else { "edit-ui" })
        .ok_or("this nightly is missing edit-ui")?;
    let data = std::fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let package = parse(data.into(), native).ok_or("incomplete or mismatched nightly UI")?;
    PACKAGE
        .set(package)
        .map_err(|_| "nightly UI already loaded".into())
}

pub(crate) fn build() -> Option<&'static str> {
    Some(&PACKAGE.get()?.build)
}

pub(crate) fn file(path: &str) -> Option<&'static [u8]> {
    Some(PACKAGE.get()?.files.get(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn archive(build: &str, files: serde_json::Value) -> Bytes {
        let header = json!({ "native": "mac", "build": build, "files": files });
        format!("#!/usr/bin/false\n{header}\nhtmljs").into()
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_running_nightly_keeps_its_own_version_and_assets() {
        let files = json!([["index.html", 4], ["assets/app.js.br", 2]]);
        let old = parse(archive("nightly-150", files.clone()), "mac").unwrap();
        let new = parse(archive("nightly-151", files), "mac").unwrap();
        assert_eq!(old.build, "nightly-150");
        assert_eq!(new.build, "nightly-151");
        assert_eq!(
            old.files.get("index.html").map(Bytes::as_ref),
            Some(b"html".as_slice())
        );
        assert_eq!(
            old.files.get("assets/app.js.br").map(Bytes::as_ref),
            Some(b"js".as_slice())
        );
    }

    #[test]
    fn incomplete_or_mixed_packages_are_rejected() {
        let files = json!([["index.html", 6]]);
        assert!(parse(archive("nightly-150", files.clone()), "linux").is_none());
        for build in [
            "v0.1.2",
            "nightly-",
            "nightly-+1",
            "nightly-18446744073709551616",
        ] {
            assert!(parse(archive(build, files.clone()), "mac").is_none());
        }
        for files in [
            json!([["other", 6]]),
            json!([["index.html", 7]]),
            json!([["index.html", 5]]),
            json!([["index.html", 3], ["index.html", 3]]),
            json!([["index.html", 3], ["../other", 3]]),
        ] {
            assert!(parse(archive("nightly-150", files), "mac").is_none());
        }
    }
}
