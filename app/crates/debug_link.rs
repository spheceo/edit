//! The server and desktop tests each link hundreds of MB of debug data. On Btrfs,
//! compress it during the final link to avoid the cost of writing it all. Rust
//! can still read zlib line tables when printing a panic backtrace.

pub fn compress_on_btrfs() {
    println!("cargo:rerun-if-changed=../debug_link.rs");
    let Some(out) = std::env::var_os("OUT_DIR") else {
        return;
    };
    if std::env::var("PROFILE").as_deref() == Ok("debug")
        && std::env::var("TARGET").as_deref() == Ok("x86_64-unknown-linux-gnu")
        && std::env::var("HOST").as_deref() == Ok("x86_64-unknown-linux-gnu")
        && std::process::Command::new("stat")
            .args(["-f", "-c", "%T", "."])
            .current_dir(out)
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout == b"btrfs\n")
    {
        println!("cargo:rustc-link-arg=-Wl,--compress-debug-sections=zlib");
    }
}
