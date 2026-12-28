/// Only the short-lived writer opens the program for writing. A fork in a
/// parallel test could otherwise inherit that handle until exec, causing
/// ETXTBSY when we launch the new program. Pass the source as data.
#[cfg(unix)]
pub(crate) fn test_program(path: &std::path::Path, source: &str) {
    let status = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            r#"umask 077; printf '%s' "$2" > "$1" && chmod 700 "$1""#,
            "write-test-program",
        ])
        .arg(path)
        .arg(source)
        .status();
    assert!(
        status.as_ref().is_ok_and(std::process::ExitStatus::success),
        "creating {}: {status:?}",
        path.display()
    );
}

#[cfg(not(unix))]
pub(crate) fn test_program(path: &std::path::Path, source: &str) {
    assert!(
        std::fs::write(path, source).is_ok(),
        "creating {}",
        path.display()
    );
}
