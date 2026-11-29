# To do

The one list of work that isn't done. An item is deleted from this file when it's done. Paths are relative to `app/`.

## Real-Mac & live checks (no code)

- **Prove on the team's Macs**: read JJ's report and `[thread]` lines, time a cold open and Play on one of his projects in Edit.app, count wake lines against `pmset -g log` after a real lid close, check headphones plugged in mid-play, window-closed recovery (~2 s resume), full-screen resize, 2× speed sound, Export dialog / share flow on macOS, teaching draft syncing to a second Mac, Script styles learned from references, and CORS video-pixel effects in Edit.app's WebKit viewer.
- **Footage local while a project is in work (`local_first.ts`)**: verify by hand on a Mac (lid close/restart mid-copy or mid-upload, second Mac opening the project, Wi-Fi off, RunPod clean, filled test volume, footage with close keyframes, 720p copy during play, lighter agent-look reader limits on M1); then widen `takesLocalMedia` to every new project and retire the old page-player / pieced-proxy layers (`playback_render.ts`, `playback_stream.ts`, `scrub.ts`, `cloud_blocks.ts`, `export_excerpts.ts`, `native_preview.ts` `joined/` and `native2/`).
- **CI Mac VM headless video**: the Check's Macs are VMs whose headless shell plays no video, so an effect reading footage's pixels is tested on Linux and by hand only (`effect_pixels.test.ts`).

## Prod ops & follow-ups

- **Commentary and horror on their channels (carry to prod)**: carry horror (22 edit lessons, 16 effects in `~/.cache/v1fx/horror/`) and commentary (`v1-web`, `v1-rotate`, `v1-tweet`, `~/.cache/v1fx/carry-court/DECISIONS.md`) from dev to prod; settle the three horror rule disagreements.
- **Courtroom and Shorts on their channels (prod & dev)**: slim `v1-windows-desktop` (55 MB) and `v1-shorts-blur-bars` (14 MB) with `remove_effect_files` on dev then prod; resolve Shorts' `final-pass` lesson beside the global frame-by-frame lesson on prod.
- **Daily Interrogation prod cleanup**: ask the 1957 murder script's chat on prod to `forget` `watermarks-zoom`, and run Retry speaker checks on the "Helpful" Mom script (`2d7c84ff`).
- **Cuffed & Caught's cleanup**: check a fresh render on prod after the strip-stacking fix.
- **Once every Mac is past nightly-97 (Marc from 84, JJ from 96)**:
  - Delete `wakeWhatPasses` and `carryOnOlder` (`serve.ts`, `script.ts`, `seams.ts`, `writer/missing.ts`), `ChooseRecordings.tsx` (`too_much`/`failed_recordings`), and `writer/missing.ts`'s `.missing-here` reader.
  - Remove `"Ready for changes"` dead code (`reviews.ts` `resumeShareJob`, Script mode's `ready` field on `review` jobs, relay allowlist `reviews:takeFix`/`declineFix`/`fixProgress`, and `accounts` cloud `reviewPage:requestFix`/`cancelFix`/`remove`).
  - Remove lessons inbox cloud half (`edit:listLessons`/`noteLesson`/`closeLesson` in `accounts` and `apps/relay/src/authz.ts`, `editLessons` table).
- **Cloudflare R2 & footage sweep**:
  - Lifecycle rules are live on `edit-dev` and `foia-render-results` (and superseded cloud exports auto-clean). Remaining: apply lifecycle rules to prod R2 bucket when ready, decide on `repack/scripts/` (417 GB) and orphan cleanup (re-run `scripts/r2-audit/` first).
  - Turn on `footage:sweep` in the `accounts` repo (`convex/footage.ts` `SWEEP = { clear: false }`) once every Mac can restore archived footage.

## Deeper engineering (architectural / profiling)

- **Signed-in startup freeze (3–8 s)**: profile a signed-in prod home to find what still blocks startup now that change logs load lazily.
- **Native renders & heavy server load**: investigate the 222-min heap/GC stall under four concurrent Cuffed & Caught renders (hourly heap logging is now live in `cache_cleanup.ts`); move native renders (`effect_beneath`, exports) off loopback `/api/cloud/preview` to read local copies or R2 directly; move map 3D tile serving off the main server thread.
- **Core ML LaMa on Apple Silicon**: fix free input dimensions via per-bucket sessions/cache folders and re-export `lama-v1.onnx` (`scripts/lama-onnx.py`) without 5-D Gathers / `output_padding` ConvTransposes (~5.8 s vs 9.3 s CPU on M1).
- **Rust native decoder latency**: first picture from a fresh decoder (181–378 ms vs 100 ms target on M1), forward-cut scrub spikes (160–356 ms), and forward-drag read-ahead (`render.rs` `ReaderPool`, `player.rs` `hint`, measure on M1 first).
- **Shared cloud export records**: export records are still per-computer, so deleting a link from another Mac can take the only cloud copy of an export recorded elsewhere.
- **Unify fetch paths**: `footageToDisk` and `footageToCloud` (`script.ts`), `cutsBetterHere`/`wholeHere` (`cloud_media.ts`), and old-path `putHashed` waiting on the registry when offline (mostly retired once `local_first.ts` widens).
- **Text removal & legacy subtitles**: ARRESTFLIX bottom mark / short "No" / glitch-transition subtitle (waits on mark-finder bake-off); partial 62–87% watermark blur ghosts; migrating pre-Nov-18 agent-coded subtitle graphics to `in_video` subtitles.

## For Sphe to decide

- **The bake-off**: Edit against Claude Desktop plus Premiere on the same cases, judged blind.
- **Akwe Pro Bold licence**: buy Desktop (and confirm App) licence from ROHH / Fontspring (`crates/edit-render/fonts/AkwePro-Bold.otf`).
- **Recorded channels' default video kind**: set Courtroom → `courtroom`, Horror → `horror`, InternetJanitor → `commentary` on their pages?
- **"COURTROOM WATCH" mark**: keep blur, or switch to a solid patch or crop (`mark_blurs.ts`)?
