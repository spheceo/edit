# Faster CI: what's left

From a change to a published nightly took 2 h 13 min on Dec 17 (nightly-144). Done: time limits on Check, the pre-push
check (`.githooks/pre-push`), the server compiled once per Check and unoptimised for its tests (check.yml `server`,
`just check-server`), acceptance run a second time when it fails once, and a test that runs past 8 minutes stopped with
its threads' stacks (`app/scripts/watch-tests.sh`). Delete this file when the items below are done.

- **The hang in s6a5.** `what_is_beneath_an_effect_is_the_timeline_below_it` hung on CI's Mac for 70 minutes on
  Dec 17 although its render cancels itself at 10 (`effect_beneath.rs` `MOST`), so something under
  `export_file_of` doesn't watch the cancel. The next time it hangs, the watchdog's stacks in the log say where: fix
  that wait.
- **A flake to watch:** `subtitled`'s `a_stretch_questioned_on_a_moving_camera_…` failed once in a full run here
  (Perez's line at 22 s not under his face) and passed 9 times after. If CI shows it again, find what it races.
- **mandalorian only:** a server test program sometimes dies at exit (SIGSEGV): NVIDIA's EGL driver tears down in
  `exit()` while a renderer thread (`edit_engine::render` `start` → `make_pipeline`) is still making a pipeline. CI's
  Macs don't have it. The fix is the renderer thread stopped before the process exits.
- **Later, maybe:** a self-hosted Mac that keeps its build between runs would bring Check down to a few minutes.
