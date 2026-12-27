---
name: run-edit-checks
description: Choose and run Edit's Rust server tests, reuse builds between suites, and follow long local builds and checks through completion. Use when running Edit server checks, waiting for a background test, or investigating Cargo lock delays in this checkout.
---

# Run Edit checks

From `app/`, choose the smallest check that covers the change.

- For one named case, use `cargo test -p edit-server --test s6b -- <case>` or `cargo test -p edit-server --lib -- <filter>`. Check that the filter matched tests.
- For several integration suites or reruns after the full check, use `just test-server s6a s6b s6c` with the relevant suite names. They share the combined executable and still run in separate processes.
- For the full server check use `just check-server`. It includes the unit tests. `just check-server tests` links every integration binary individually and is useful for comparing runners.

Keep Cargo commands using this checkout's target directory in sequence. A build-directory lock or the machine's `rustc-queue` message means the command is waiting its turn. Keep that command and use the time for independent work.

Wait on the original command's completion. In Codex, pass its session ID and empty input to `write_stdin` with a long yield. In Claude Code, use the background task's completion notification or a blocking task result when available. A fixed sleep followed by a log read can last minutes past completion. Check the final exit status and failures before reporting success.
