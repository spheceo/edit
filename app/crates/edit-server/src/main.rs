//! `edit-server serve|cloud|update|support …`: see commands.rs.

fn main() -> std::process::ExitCode {
    edit_server::commands::main(std::env::args().skip(1).collect())
}
