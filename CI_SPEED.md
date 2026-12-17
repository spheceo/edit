# Faster CI: what's left

From a change to a published nightly took 2 h 13 min on Dec 17 (nightly-144). Already done: time limits in
`check.yml` (a hung test fails in minutes) and the pre-push check (`.githooks/pre-push`). Delete this file when both
items below are done.

## 1. Build the server once, not four times (after tonight's nightly)

Each Mac job (`server-1`, `server-2`, `server-unit`, `acceptance`) compiles the ~254k-line server from scratch:
~16 minutes each, with the tests themselves running ~2 minutes. GitHub gives us 5 Macs at once, and the release build
uses them too, so jobs also wait 8-16 minutes in line.

- One Mac job builds the server's test programs and the debug server once (`cargo nextest archive`, or `cargo test
  --no-run` and upload the binaries), then `server-1`, `server-2`, `server-unit` and `acceptance` download them and
  only run.
- Expected: Check in ~20 minutes instead of 35-45, and no runner queue.
- Try it on a branch (Check runs on pull requests) and merge only when it's green there. Not before a nightly.
- Later, maybe: the server's tests at opt-level 0 in CI (deps stay optimised); measure first. A self-hosted Mac that
  keeps its build between runs would bring Check down to a few minutes.

## 2. The test that hung for 70 minutes (after PR #210 lands; it edits that file)

`what_is_beneath_an_effect_is_the_timeline_below_it` (`app/crates/edit-server/tests/s6a5.rs`) hung on CI's Mac on
Dec 17 and passed on the rerun. It's probably a wait with nothing to end it: find it and give it an end. The same run's
acceptance failed on "play 3 s: the playhead didn't move" (the virtual Mac's player) and passed on the rerun: retry
that once inside the acceptance job, so a flake doesn't rerun all of Check.
