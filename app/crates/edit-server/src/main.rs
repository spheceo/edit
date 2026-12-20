//! `edit-server serve|cloud|update|support …`: see commands.rs.

fn main() -> std::process::ExitCode {
    if let Some(exit) = edit_engine::util::media_guard_main() {
        return exit;
    }
    if let Err(why) = edit_server::package::load() {
        eprintln!("edit: {why}");
        return std::process::ExitCode::FAILURE;
    }
    edit_server::commands::main(std::env::args().skip(1).collect())
}
