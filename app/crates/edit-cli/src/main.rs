//! `edit`: see lib.rs and dispatch.rs.

use std::process::ExitCode;

fn main() -> ExitCode {
    // A closed pipe (`edit projects | head`) ends the command quietly, as other Unix tools do.
    #[cfg(unix)]
    // SAFETY: restoring SIGPIPE's default disposition before any thread starts.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("edit: {error}");
            return ExitCode::from(2);
        }
    };
    match runtime.block_on(edit_cli::dispatch::main(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(fail) => {
            if !fail.message.is_empty() {
                edit_cli::err(&format!("edit: {}", fail.message));
            }
            ExitCode::from(u8::try_from(fail.code.clamp(0, 255)).unwrap_or(1))
        }
    }
}
