# Edit Rust migration handoff

Paused on 17 December 2026 on mandalorian, at Sphe’s request. The next work belongs on a different machine. **No nightly, tag, deployment or push was authorized for this handoff.**

## Read this first

The code checkpoint is `6fdbc9549f7632d0b273c48232977975d8d8b846`. The commit containing this document follows it. The closing checkpoint contains 35 files, including eight previously untracked source files. It brings together changes from several parallel workers. **Do not ship this checkpoint. The final source tree has never passed a combined build or a combined test run.**

The goal is to restore the user-visible behavior lost in the move from the Bun/TypeScript server to Rust. Edit was already in use by a team with real projects. A successful endpoint response, a compiling tool or a schema mentioning an option is insufficient evidence that the old workflow works. Use the old code and tests as the reference, run the actual workflows in dev, and retain existing fixes made after the migration.

The last active code work was the editing agent's slim FFmpeg compatibility pass. The agent was interrupted while checking automatic frame selection and comparison grids. The remaining compiler and lint processes were deliberately stopped for resource pressure. There was no final compiler verdict. No agent should be assumed to be finishing anything in the background.

**Fastest safe way to continue**

1. Recover the checkpoint and this document together. Verify the tree before updating or merging anything.
2. Read the local `AGENTS.md`, the three migration sections in `TODO.md` and this file. The TODO entries were deliberately left intact during the pause. Many now have code awaiting proof.
3. Get the combined Rust server, tests and CLI compiling. Check the interrupted FFmpeg work and the module wiring first.
4. Run the focused regression suites, then all server shards, then the Mac acceptance and dev workflow checks. Record what actually ran, including skipped tests.
5. Reconcile the remaining TODO items against the Bun implementation. Keep unfinished items in TODO.md. Remove this temporary handoff once its useful information has been absorbed.
6. Report remaining risks to Sphe. Release only on a separate explicit instruction.

## Getting this exact tree onto the next machine

At pause the local branch was `main`. The locally cached `origin/main` was `95b4be3df70a2801a6273ba2be730381a4e966b8`. That is a local observation, not a fresh remote query. The code checkpoint is **19 commits ahead** of that base. With the handoff commit there should be 20. A normal clone or pull may omit this work.

A small incremental Git bundle is prepared outside the repository on mandalorian at `/home/sphe/Downloads/edit-rust-migration-6fdbc954.bundle`. It contains the main history after the base, including this handoff. It needs a repository that already contains the base and its ancestors. It contains no build caches, Edit homes, recordings, credentials or running services. It has not been transferred to a different computer. Copy it by an approved private route when continuing.

Use these commands on the destination once it has the bundle. Start in an existing Edit repository or a normal full clone. Change the bundle path to its location on that machine. Fetching into a separate ref preserves the currently checked out branch.

```sh
bundle="$HOME/Downloads/edit-rust-migration-6fdbc954.bundle"
git status --short --branch
git cat-file -e '95b4be3df70a2801a6273ba2be730381a4e966b8^{commit}'
git bundle verify "$bundle"
git bundle list-heads "$bundle"
git fetch "$bundle" refs/heads/main:refs/remotes/mandalorian/migration-paused
git merge-base --is-ancestor 6fdbc9549f7632d0b273c48232977975d8d8b846 refs/remotes/mandalorian/migration-paused
git diff --stat 6fdbc954 refs/remotes/mandalorian/migration-paused
git log --oneline --reverse 95b4be3d..refs/remotes/mandalorian/migration-paused
```

The diff after the code checkpoint should contain only this file. If the prerequisite is missing, fetch the normal repository history from its trusted remote, including the base. A shallow checkout may need deepening. If the destination has diverged, preserve both histories and inspect the difference. Do not hard reset, force push, or overwrite a dirty checkout. On a clean checkout with the appropriate branch selected, a fast-forward is sufficient if the current commit is an ancestor.

```sh
git merge --ff-only refs/remotes/mandalorian/migration-paused
git status --short --branch
git diff --check 55e9cc4b..6fdbc954
```

An alternative on a clean destination is to inspect the imported ref on a new local branch before merging. If a new checkout is needed, follow the project's T3 checkout rules. Do not make shell worktrees. No app data migration or production credentials are necessary to build the checkpoint.

The bundle can be recreated on the original machine if needed, using the commit containing this file as the end of the range. Check that main still points at the intended handoff first. This keeps later work out of the bundle.

```sh
git log -1 --oneline main
git bundle create "$HOME/Downloads/edit-rust-migration-6fdbc954.bundle" refs/heads/main ^95b4be3df70a2801a6273ba2be730381a4e966b8
```

## Where to look for the specification

- The old server for this audit is `nightly-137^{commit}`, which resolved here to `cb3615f2ffceb65826225d88fe9cca1536acfd40`. The annotated tag object has a different hash. Use the commit directly if the destination lacks the tag.
- `nightly-145^{commit}` resolved to `a5bc045c869fa9d56197faff03ce2445d6545952`. This is useful for reproducing reports from the team. Do not assume a later source build is that nightly.
- The Rust code lives in `app/crates/edit-server/src` unless a different path is given. Integration tests live in `app/crates/edit-server/tests`. CLI and engine code are in sibling crates.
- See TODO.md headings “The edit agent's checks and tools, the rest of the Bun port”, “Prod ops & follow-ups” under the script and tool entries, “Subtitles, voices and languages”, and the December 17 waits and preview issues under “Deeper engineering”. Other backlog such as old Writer storage names and cloud cleanup has separate retirement conditions.
- Old commentary and horror features were removed intentionally according to the project list. Check retirement decisions before reintroducing old behavior. Treat the retained team's everyday capabilities as the target.
- There was a local draft ref `refs/drafts/share-languages` at `c3c90ac8da531c59ab051887b529cdd2b2496806`. Its changes were applied and revised in the checkpoint. The private draft ref is unnecessary for continuing and is not a dependency of the bundle. Do not reapply it.
- For the YouTube behavior also compare `5bfe4a7a^:app/apps/server/src/script/youtube.ts` if available. The older writer paths moved during the rename.

Useful read-only comparisons from the repository root follow.

```sh
old=cb3615f2ffceb65826225d88fe9cca1536acfd40
git ls-tree -r --name-only "$old" -- app/apps/server/src app/apps/server/test
git show "${old}:app/apps/server/src/reviews.ts"
git show "${old}:app/apps/server/src/writer/transcription.ts"
git show "${old}:app/apps/server/test/kept_hearing.test.ts"
git diff --stat 55e9cc4b..6fdbc954
git show --stat 6fdbc954
git log --oneline --reverse 95b4be3d..6fdbc954
```

## Commit map

These are local commits in chronological order. The earlier work is included so the next machine does not lose unrelated fixes. Several commits depend on later wiring. Build the complete checkpoint first.

| Commit | Work or reason to retain it |
| --- | --- |
| 78e2a157 | Keep graphics for export and hold the project cloud lock during rendering. |
| 2d2ee4ae | Restore Home's live agent activity indicator. |
| 74962d20 | Read old script chat roles and send long transcripts through stdin. |
| 0b6b8535 | Native M1 verification helper and window recording skill. Native operation still unproven. |
| 55e9cc4b | Prior YouTube and script recovery pass and guest-review safeguards. Last separately tested server baseline in this session. |
| d61e13d4 | Stalled preview fallback, paused encoder cleanup and acceptance timing. |
| 228a38f1 | Free first speech pass and paid transcription over selected intervals. |
| c0c27411 | Connect CLI waits to live operations and include clean detection in waits. |
| 569bdf64 | Restore queued export preparation after a restart and retry eligible failures after an update. |
| 57738d97 | YouTube B-roll ranges and review_motion from an export. |
| bbdc88ec | Cut-in coverage, opening scans and smoothing. Integration and still-image changes are in the checkpoint. |
| 19fb9edc | End-of-turn checks, project brief, face and audio checks, tool guards and CLI brief. |
| 1367ac10 | Remote logs, timelines and timings for signed-in admins. CLI job filtering follows in checkpoint. |
| 18fe163c | Defer completion notices until automatic checks and changes finish. |
| 8801b84d | Restore cloud playback render lookup and playback-aware background fills. |
| 4e2b42db | Playhead speech, teaching drafts, queued notes and one-time render failures in chat. Depends on feedback.rs from checkpoint. |
| a4ef6aba | Intro sound matching and placement reporting. |
| c6d23aa8 | Script words, missing footage, research, review routing, Trello and handoff. Depends on a reviews.rs hook from checkpoint. |
| 6fdbc954 | Unfinished combined integration. Includes all modules and tests still in the working tree when Sphe paused the port. |

The main parallel migration pass is the range `55e9cc4b..6fdbc954`. It touches 93 files with 13,063 additions and 1,154 deletions. These are diff statistics, not a percentage of parity. In particular, a worker committing an implementation does not establish that its runtime path works.

## Evidence and its limits

| Check | Result before the pause | What remains |
| --- | --- | --- |
| Web Vitest on Linux | 126 files, 838 tests passed with two workers during this pass. Happy DOM emitted local image request diagnostics. | Repeat after final integration, including typecheck and lint. |
| Engine media background tests | Three passed on Linux. Repeated frames, timeout cleanup and foreground priority. | Real Mac VideoToolbox stall, suspend, crash and wake behavior. |
| CLI formatting tests | Worker reported three commands::tool tests passed independently. | Combined CLI and server including later remote job filtering. |
| Editing tools | Worker reported four tests using real edit-core and isolated helper dependencies, a 640×180 FFmpeg comparison and a metadata-only test compile. | The isolated harness did not exercise the whole application. The last FFmpeg packaging edit happened afterward. |
| Initial language draft | A library check passed with two unused imports. The imports were removed. Another intermediate library check passed with an unused script import. | Both were taken while code was changing. Neither represents the saved tree. |
| Full server tests | An early check stopped because looks.rs had not been written yet. It exists now. A subsequent full test build printed two then-unused board and shutter warnings before being stopped. | No complete server suite result. The later plan code calls those helpers. Recheck them and all tests. |
| Clippy | First queued, then stopped. A one-core rerun was stopped at Sphe's pause. | No final lint result. |
| Prior 55e9cc4b work | 45 server integration tests and three focused units passed then, plus 838 web tests and targeted lint. JJ's exact link returned correct title and duration twice on Linux dev. | This proves the earlier metadata check only. No full 5 h 17 min 23 s download or live Chrome credentials test. |
| Prior 74962d20 M1 trial | A seeded legacy “Do so” follow-up worked on a 50,001-word script and the Home agent indicator appeared and cleared. | Headless Chromium with SwiftShader, Script view, old revision. No native Mac or new migration coverage. |

Local Linux scratch logs, if still present, are `/tmp/langcheck`, `/tmp/combined-check`, `/tmp/migrate2`, `/tmp/migrate3`, `/tmp/migrate-lint`, `/tmp/migration-low-lint`, `/tmp/migration-web` and `/tmp/migration-engine`. They are disposable, partial and outside Git. Do not wait on the old processes. They were stopped.

## Resource limits and restart procedure

The original Linux host was actively rendering work for the team. Sphe saw 84% CPU, 27.8 GB of 31.2 GB memory and 456 GB of 475 GB disk in use. Concurrent server lib and test builds alone held roughly 9 GB of resident memory. There were already large media processes running independently. The migration's compiler processes and agents were stopped. Only inactive Rust incremental cache directories older than a day under `app/target/debug/incremental` were cleared. The filesystem reported about 29 GB free afterward. The production server, footage, scripts and application homes were left alone.

Keep this work off that machine until requested. On the destination, check available resources before choosing build concurrency. One coordinator should own Cargo. Parallel agents editing independent source files are fine when requested. Avoid parallel copies of this server being compiled, and avoid measuring a build while its source is still moving. Test artifacts can take many GB. Use a separate dev home. No need to copy target, dist, node_modules, the entire home directory or credentials.

The old Bun server test commands in some project guidance no longer apply to the Rust implementation. The current app/Justfile has the actual shards. A conservative first sequence on the new machine follows. These are future steps, not checks already performed.

```sh
cd app
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=1
export RUST_TEST_THREADS=2
df -h .
rustc --version
cargo --version
git status --short --branch
cargo fmt --all --check
cargo check --locked -p edit-server --lib --tests --message-format short
cargo clippy --locked -p edit-server -p edit-engine -p edit-cli --all-targets --no-deps -- -D warnings
```

Do not disable lints globally to get green output. The project denies unchecked indexing, string slicing, unwrap, expect and panic in production paths. Some new tests may need the same narrowly scoped allowances as other test modules. Check warnings in modules such as cutin.rs, retry_after_update.rs, reviews.rs, waits/live.rs, the language files, and the new editing helpers.

```sh
cargo test --locked -p edit-engine --lib -- background_tests
cargo test --locked -p edit-cli --lib -- commands::tool
cargo test --locked -p edit-server --lib -- reviews:: earlier_videos:: effects_in:: hearing:: transcribe:: waits:: retry_after_update:: end_check:: checks:: mcp::tools:: script:: speaker_captions::
cargo test --locked -p edit-server --test remote_log_access --test s5b --test s6a --test s6a3 --test s6a5 --test s6b --test s6c --test s7a --test s7b --test p2_script_parity
just check-server unit
just check-server 1/2
just check-server 2/2
just check-rust
just check-web
just types-committed
just lint
```

For low disk, run test targets separately and watch remaining space. The focused test commands and the Justfile may use different profile settings. Stick with the Justfile when capacity is tight to avoid additional artifacts. The earlier low-optimization local server build used `--config 'profile.dev.package.edit-server.opt-level=0'`. It was slow and was interrupted. The native Mac acceptance checks are separate from this list. Confirm which tests skip for absent Chrome, GPU, Apple frameworks or FFmpeg.

## Remaining work by feature

All paths in this section are relative to `app/crates/edit-server/src` unless specified. These are review and verification instructions for someone continuing the port. Some are concrete differences already observed. Others are failure cases that still need to be tested.

### 1. Review links, language versions and exports

**Start here.** This is the largest unproven integration owned by the coordinator. Compare the old `reviews.ts`, `languages.ts`, `reviews_share.test.ts`, `reviews_full.test.ts`, `languages.test.ts`, `reviews.test.ts` and `review_check.test.ts`. Inspect `reviews.rs`, `reviews/copy.rs`, `languages.rs`, `earlier_videos.rs`, `effects_in.rs`, `effects/ready.rs`, `routes/reviews.rs`, `feedback.rs` and tests/s5b.rs.

What changed in the checkpoint

- The UI share path accepts ordered language codes and an optional target review. The agent can request languages for a fresh export. Supplying an already-rendered path together with a translation should give a useful refusal.
- The share prepares translations, snapshots the project, exports the main version and additional languages, and persists per-language steps for restart. Alternate entries have their own video, poster, metadata and full-quality download. Updating a full key must preserve every other language and refuse an obsolete version.
- Review descriptions now include section timings and a separate timed speaker transcript. Transcript times account for clip start, speed and source offsets. Muted tracks and quiet audio are filtered. The primary description now uses the snapshot and requested language, including when the first language is not English.
- A review copy can reuse export chunks by key, rejoin them with the current audio, then verify the copy. The Mac path tries VideoToolbox. A failed or invalid copy falls back to a whole software encode. The local filename for a replacement uses the exported content hash while the review link keeps its version identity.
- Graphics translations ask for visible string changes, make a separate effect folder, and render the copy. The draft's destructive replacement of an existing folder was removed. Name collisions get a separate folder. Nested translation uses a nonblocking lock attempt to avoid cyclic waits.
- Earlier videos are matched by title or a unique duration on a known channel. A matching export is translated only as far as it is used. Cleared footage may need restoring first.

Checks before trusting the code

- [ ] Exercise the actual Share dialog with English only, Spanish only, English plus Spanish plus German, a non-English primary, and replacement of an existing version. Verify language order, metadata, titles, duration, poster, waveform and downloads on the review page, including a later change to translated graphics with unchanged English footage.
- [ ] Simulate two full-quality uploads completing close together. Confirm read-modify-write of the complete language list is serialized. Confirm an old completion cannot attach itself to a newer replacement under the same path.
- [ ] Stop after the first export, after one upload and during publication. Resume with one version and no duplicated translation or orphan upload. Try Cancel during each step. Confirm the right project owns the version when sharing into a different review. Check approval and permissions before replacing anything.
- [ ] Verify chapter and word timestamps for an opening-only export and edits made while a share runs. Specifically check that a transcript never exposes lines after the end of the exported range or text that should stay private under censoring. The old implementation's handling of audio mutes deserves explicit review.
- [ ] Inspect translated graphics with quotes, escaped text, nested HTML and template strings. The current filter deliberately rejects complex replacements. Ensure no code is changed, no valid team effect is overwritten, and failures leave the original playable with a clear report. Test two earlier videos referring to each other and two legitimate parallel translations of the same earlier video.
- [ ] Test review copy reuse on a two-chunk export, change one chunk, then change only audio. Check duration, frames, decoding, audio sync and cancellation. The worker's version does not reproduce every old progress notification, parallel piece scheduling or explicit odd-encoder comparison. It separates codec caches and checks the final copy. Compare the old piece selection logic and stale-cache handling.
- [ ] Test the error path when transcript upload fails. At present that error is logged and the share can continue without a transcript. Confirm desired parity with Bun.
- [ ] New test names include `translated_download_only_updates_the_same_versions_language` and `review_words_follow_clip_times_speed_and_speaker`. The s5b test now includes a two-piece FFmpeg manifest. It has not run at the saved revision.

### 2. Exports held for graphics, retries and restart

See `exports.rs`, `export_steps.rs`, `routes/exports.rs`, `jobs.rs`, `retry_after_update.rs` and the startup hooks in `lib.rs`. Compare `retry_after_update.ts`, `export_steps.ts` and corresponding old tests.

- [ ] Start an export as a new graphic begins rendering. Verify a persistent waiting job appears, the UI shows each graphic and time remaining, and a restart resumes once. Cancel while held and confirm no delayed export appears. Repeat with smoothing and a language being generated.
- [ ] Check that the retry worker runs only while idle, takes one item, and consumes its marker once per build. Exercise a failed export, a share with a completed export but failed upload, a new successful export since failure, an approved review, an unknown cloud holder, a remote holder and a new operation started during a cloud query.
- [ ] Confirm a share continues at its failed step without unnecessary re-rendering. Check old failure records with no build value, dev builds with the same version identifier, and the target project's approval when using another review link. Inspect the initial `last-build.json` behavior on a preexisting home before enabling real account data.
- [ ] Validate the exact fields in `jobs.json` before and after a crash, including retry flags and the original output and watermark. Retain the existing export lock and graphics protections from 78e2a157.

### 3. Script transcription, speaker identity and paid usage

Compare `writer/transcription.ts`, `writer/exact.ts`, `writer/caption_turns.ts`, the speaker spill logic and `test/writer/rough.test.ts`. Inspect `script/speech.rs`, `script/work.rs`, `script/imports.rs`, `script/turns.rs`, `script/exact.rs`, `script/share_words.rs`, `script/scripting.rs` and `transcribe/joined.rs`.

- The new code reuses per-recording words, including some partial hearings and name hints. The selected-clip pass combines audio intervals with padding and maps results back to the source clock. It attempts to preserve existing word and clip IDs.
- **Known difference** — the agent implemented boundary interpolation and speaker voting around retained IDs. It did not restore the old full draft-plan rebuild and comprehensive note reanchoring. Check a correction, highlighted word, cut, speaker change and note anchored in a gap before and after exact refinement. Recover any detached note without silently pointing it at another word.
- [ ] Test a two-recording compilation with identical local timestamps, a boundary inside a sentence and duplicate speaker numbers. Reopen it in Edit and check speakers stay with their own sources. Confirm free words never populate the exact full-transcript slot.
- [ ] Exercise a partial exact hearing, a gap, an overlapping selection and a repeated unchanged build. Count actual requests through a mock. Verify that exact words are reused, previously paid spans are not charged twice, and case names are passed only when appropriate.
- [ ] Test credit exhaustion, a quota recovery, restart between reading and writing, a user correction arriving during refinement, and an interrupted agent revision. Existing old interrupted turns can still require manual recovery. Check the memory cap and long source handling before real multi-hour inputs.
- [ ] Verify long legacy conversations and a follow-up such as “Do so” still work. Preserve chat roles, comments and the complete transcript after reload. This was only demonstrated before the larger port.

### 4. Footage imports, research, missing recordings and handoff

See `drive_import.rs`, `script/imports.rs`, `script/links.rs`, `script/missing.rs`, `script/media.rs`, `script/casefiles.rs`, `script/research.rs`, `script/trello.rs`, `script_handoff.rs`, `routes/channels.rs` and `reviews.rs`. Compare old `writer/imports.ts`, `writer/missing.ts`, `writer/casefiles.ts`, `writer/media.ts`, `writer_handoff.ts` and `trello_stages.ts`.

- [ ] Import one YouTube video plus a Drive folder with multiple recordings, a PDF and duplicate links. Test new and older saved compilation folders. Verify stable source indexes, ordering, lengths, clocks, waveform and which recording each clip references.
- [ ] Inspect PDF extraction and the producer's article. Confirm facts are available to research, extraction resumes once, temporary material is removed, and untrusted document content cannot control the agent.
- [ ] Test a file whose header says longer than playback permits. Confirm the right note appears and no script segment extends beyond playable footage.
- [ ] Simulate a missing recording returning after the short retry hold. Compare the old 30-minute policy, when it stops for a written script, how rejoin affects prior corrections, and how omitted cases are communicated. Confirm no second complete import starts.
- [ ] New local build markers allow some interrupted builds to resume. Older interruptions and agent revisions can still need recovery. Confirm shutdown while uploading a Drive master and the next handoff setting the cloud key. Confirm recordings are available to a second machine and the token and research carry over.
- [ ] Verify Trello transitions on a throwaway board only. Cover shared, done, unchanged share and a board with no matching stages. Confirm a retry never moves the wrong card or duplicates a move. Live Trello, Drive, Scribe and cloud handoffs remain unverified.

### 5. Edit-mode hearing and caption placement

Inspect `hearing/first.rs`, `hearing/kept.rs`, `hearing.rs`, `transcribe.rs`, `transcribe/joined.rs`, `captions_core.rs`, `watch/mod.rs` and `speaker_captions.rs`. Compare `first_hearing.ts`, `kept_hearing.ts`, `mac_speech.ts`, `youtube_words.ts` and `captions.ts`. The speaker-flip code actually lives in old captions.ts around lines 1508 and 1588.

- [ ] For eligible long imports verify free timed YouTube captions, then Apple speech on supported Macs, then the paid fallback. Confirm older Macs, Linux, missing captions, empty audio, and full exact requests still work.
- [ ] Trace foreground subtitles from `captions_core::transcript_of` into `hearing::refine`. Use actual timeline audio intervals. Background project-less reads must not launch paid refinement. Re-check late case names and that speakers are named again after new intervals are heard.
- [ ] The new visual correction keeps an isolated speaker flip suppressed unless the original speaker is visible without the held speaker. Verify both visible, neither visible, privacy masks, moving cameras and captions already burned in. Validate on a Mac because Apple Vision is not exercised on Linux.
- [ ] Compare selected audio duration, overlap, three-second padding, sound events, user corrections and the identities after merging. Verify repeated names do not transfer to an unrelated voice with the same provider index.

### 6. Editing tools, graphics and last interrupted changes

Inspect `mcp/tools.json`, `mcp/tools/mod.rs`, `plan.rs`, `cutin.rs`, `looks.rs`, `transitions.rs`, `edit.rs`, `footage.rs`, `media.rs`, `look.rs`, `frame_picks.rs`, `frame_review.rs`, `script.rs`, `motion.rs`, `effect_tools.rs`, `effect_compare.rs`, `broll/ranges.rs` and `app/scripts/build-slim-ffmpeg.sh`. Check old `cutin.ts`, `edit_plan.ts`, `edit_tools.ts`, `frame_picks.ts`, `effect_tools.ts`, `frame_compare.ts` and corresponding tests.

- **Interrupted at pause** — the slim FFmpeg filter list gained metadata. The grid uses drawbox and drawtext, with font loading near the beginning of effect_compare.rs. Inspect the packaged font path, escaping and shipping path. Verify the actual bundled slim FFmpeg supports the filters on each platform. A system FFmpeg pass alone cannot prove that. The agent had not given final confirmation or committed those edits separately.
- [ ] Check all eight previously unavailable plan operations using real calls. They are `cover_cut_in`, `transition`, `evidence_board`, `film_look`, `red_quote`, `annotate`, `call` and `both_ears`. Exercise dry-run, aliases, bad ranges, validation failure, no partial save, revision races, one undo and smooth jobs starting only after a successful save. Check schema descriptions against actual argument units.
- [ ] Direct cover and plan cover must agree. Examine trimmed opening cuts, creator text, shot span math, voice placement, push and dissolve, future-footage rejection, optical flow, and retrying over an existing cover. Still-image support in the checkpoint uses a full-frame image with push. It does not recreate the retired Windows Photo Viewer or desktop. Desktop-only arguments are refused. Check whether any supported channel still expects a specific replacement.
- [ ] Ensure tidy affects only the current turn unless explicitly asked, and that relabelling two people cannot merge them accidentally. Test set loudness, sound under speech, both ears and slowdown crossing a cut.
- [ ] Exercise automatic frame selection, zoom, reference comparison, labeled grid, language, watermark, pending-effect waits, and the longer effect inspection flow. Validate the pasted-review handler with visible comments and a private or malformed link. Confirm guest restrictions still block it where needed.
- [ ] Confirm a cloud B-roll range can be used from another machine without downloading the whole video. Check duration, cache identity, retry and motion review over a real rendered export. Mac read_upload remains unverified.
- [ ] Tests in s6a, s6a5, s6c and s7b previously expected missing features. Check that the new tests exercise successful behavior or meaningful validation and add positive integration cases where only a rejection was tested.

### 7. Agent quality, context and guest boundaries

See `end_check.rs`, `turn_end.rs`, `agent/mod.rs`, `agent/context.rs`, `addons.rs`, `checks/`, `house_pass.rs`, `library_tools.rs`, `mcp/tools/review.rs`, `feedback.rs`, `effects/render.rs`, `mcp/review_guard.rs` and `app/crates/edit-cli/src/commands/tool.rs`.

- [ ] Verify an opted-in channel triggers one end check with the correct changed span. Confirm completion notifications wait for repairs. Check cancellation, a retry, no edits made, a failed repair, a whole-edit check and the absence of endless self-triggered work.
- [ ] Inspect the project brief and chat context through the actual agent. Confirm lessons, memories, unsolved notes, required intro sounds, speech near the playhead, teaching drafts and effect render errors show once when expected. Validate the case-name lookup on source changes and cache invalidation.
- [ ] Ensure team comments are claimed once, numbered consistently and requeued when the turn fails. A context read should never take a guest review claim. Try a guest note asking to read another project, browse, export or share. Ensure those calls fail throughout tool retries, automatic turns and subagents. Recheck the next independent team turn can use its normal tools.
- [ ] Verify foreground face checks, text and pictures over faces, a zoom missing its subject, voice mismatch, required sounds, unstarred house words and half-second B-roll glimpses. Compare accuracy and time on a fixed dev fixture with real footage, including a false-positive pass. Several checks depend on Mac Vision.
- [ ] Run guard tests for unused advertised tools, options and add-ons. Check typed serde fields are recognized. Scanning source for an option string alone cannot establish runtime parity.

### 8. Waits, cloud playback, logging and machine behavior

- `waits.rs` and `waits/live.rs` are connected from lib.rs. Check `edit wait` and command-specific waits for script build, import question, review notes, upload, graphics, idle and clean detection. Confirm they attach to existing jobs, terminate on cancellation, and distinguish missing, failed and still running. Upload progress currently uses resumable journals without a reliable ETA.
- `routes/logs.rs`, `log_read.rs` and the final `remote_cli.rs` change restore signed-in admin reads and job filtering. The latter was added after the main compile began. Use fixtures for signed-out, non-admin, ambiguous name, no data, valid job, malformed pattern and timezone. No live team logs were accessed for this port.
- `playback.rs`, `routes/playback.rs`, `cloud_blocks.rs` restore lookup, local caching and range streaming for matching cloud renders. Confirm the exact old hash with a saved nightly fixture. Verify stale records, expired heartbeat, buffering, a second viewer and project changes while downloading. Cloud excerpt preparation and native heartbeat integration still need review. The web client already sends warmPlayback updates. Trace the actual native route before adding another timer.
- `app/crates/edit-engine/src/media.rs` and `app/scripts/acceptance.ts` handle a stalled hardware preview, cleanup and playback timing. Mac tests should include silent hangs, repeated frames, intentional suspension, crash and graceful quit. Verify no paused orphan FFmpeg survives and a stalled hardware encode switches to software. Do not interrupt anyone's production jobs to run these tests.

## Separate earlier operational issues

- JJ's link was `https://www.youtube.com/watch?v=avTBdmwLYbs`. The patched check returned 19,043,000 ms without a warning in 0.47 s and 1.29 s. Test an authorized small real import and the downloaded media path. The relay check precedes downloader fallback. Chrome sign-in is limited to explicit age or membership restrictions and goes directly. Do not send personal cookies through proxies or use them for bot checks.
- The verification Mac previously logged 42 missing script-body warnings from existing dev records. Preserve the distinction between a bad dev cloud record and a failure introduced by this port. Never repair a dev record by writing into production.
- The M1 pilot used headless recording. Previous recordings missed frames and opening interactions. A native driver and permission preflight exist, but the owner asked to hold off using the pointer while working. Do not take over a Mac, request OS permissions or run a native recording without fresh coordination. Read `.agents/skills/verify-m1/SKILL.md` before an authorized M1 run.
- The prior M1 dev home, signed-in session and compiled artifacts are independent of this checkout. Confirm the actual machine, commit, dev relay, port and home before any new checks. Keep shared channel data read-only. Avoid logging credentials, project titles or account details in a recording.
- No before/after benchmark has established the performance benefits of the Rust migration. Measure only after correctness, using identical fixtures and hardware. Record first frame, scrubbing, import, rendering, memory, startup, idle work and paid seconds of transcription. Never infer speed from the implementation language.

## Suggested finish criteria

1. A clean combined build, formatting and lint, all relevant engine and CLI tests, every server shard and web checks at one recorded revision. List skips and their reasons.
2. End-to-end dev trials of the high-impact workflows above with real input, including interrupted operations and one multi-machine review. Follow the in-app-agent skill for agent-driven trials. Fix failures in the product, not in the saved project.
3. Run the Mac checklist from AGENTS.md on designated test hardware, covering native playback, cloud-only cuts, full screen, script sync, restart, Wi-Fi interruption and competing editors. Use isolated test data. Do not clear production caches to demonstrate a cold start.
4. Update TODO.md only with verified outcomes. Separate remaining port differences, environment blockers and unrelated product backlog. Keep the restoration work distinct from old-name cleanup, cloud sweeps, system updates and production operations.
5. Provide Sphe with exact revisions, real tests, remaining limitations and any behavior deliberately changed. Request release approval separately. Nothing in this document authorizes a nightly.

## Short prompt for the next agent

> Continue the paused Edit migration on this machine. Read AGENTS.md, MIGRATION_HANDOFF.md and TODO.md. Confirm commit 6fdbc954 and its handoff commit are present before editing. Start with the combined compile and regression checks, then compare the outstanding behavior to the Bun source at cb3615f2. Prioritize correctness of script timing, language sharing, export retries, guest isolation and actual editing tools. Preserve all existing work, keep dev isolated, coordinate Cargo so you don't exhaust the machine, and report concrete evidence. Do not publish, deploy or control a user's desktop.
