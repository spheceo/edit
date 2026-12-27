#[path = "../debug_link.rs"]
mod debug_link;

fn main() {
    debug_link::compress_on_btrfs();
    // The page's calls into the window (src/preview.rs, src/notices.rs): allowed by name in capabilities/page.json.
    let manifest = tauri_build::AppManifest::new().commands(&[
        "preview_open",
        "preview_place",
        "preview_project",
        "preview_patch",
        "preview_sources",
        "preview_frame",
        "preview_play",
        "preview_pause",
        "preview_position",
        "preview_hint",
        "preview_rate",
        "preview_volume",
        "preview_close",
        "notices_status",
        "notices_allow",
        "notices_post",
        "notices_test",
    ]);
    if let Err(error) =
        tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
    {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
