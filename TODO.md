# To do

The one list of work that isn't done. An item is deleted from this file when it's done. Paths are relative to `app/`.

## Real-Mac & live checks (no code)

- **Prove on the team's Macs**: read JJ's report and `[thread]` lines, time a cold open and Play on one of his projects in Edit.app, count wake lines against `pmset -g log` after a real lid close, check headphones plugged in mid-play, window-closed recovery (~2 s resume), full-screen resize, 2× speed sound, Export dialog / share flow on macOS, teaching draft syncing to a second Mac, Script styles learned from references, and CORS video-pixel effects in Edit.app's WebKit viewer.
- **Footage local while a project is in work (`local_first.ts`)**: verify by hand on a Mac (lid close/restart mid-copy or mid-upload, second Mac opening the project, Wi-Fi off, local removal on Linux, filled test volume, footage with close keyframes, 720p copy during play, lighter agent-look reader limits on M1); then widen `takesLocalMedia` to every new project and retire the old page-player / pieced-proxy layers (`playback_render.ts`, `playback_stream.ts`, `scrub.ts`, `cloud_blocks.ts`, `export_excerpts.ts`, `native_preview.ts` `joined/` and `native2/`).
- **CI Mac VM headless video**: the Check's Macs are VMs whose headless shell plays no video, so an effect reading footage's pixels is tested on Linux and by hand only (`effect_pixels.test.ts`).

## Prod ops & follow-ups

- **Text blurs don't travel with a project** (Nov 29, Gen Alpha moved from kenobi/grogu to mandalorian): the tracked blur's record (`text_blur.ts` `laidOf`, the finder's reads) is this computer's own, and `lay()` takes out every "Text blur" clip it has no record for. Opening the project here re-ran removal from scratch and took out its 663 blurs twice; Stop didn't hold, since a read already under way finished and laid an empty plan. Fix: the record travels with the project (or `lay()` leaves blurs over files this computer never read), and a Stop drops reads in flight instead of laying them. Also opening a project on another computer resumed its removal at all.
- **Commentary and horror on their channels (carry to prod)**: carry horror (22 edit lessons, 16 effects in `~/.cache/v1fx/horror/`) and commentary (`v1-web`, `v1-rotate`, `v1-tweet`, `~/.cache/v1fx/carry-court/DECISIONS.md`) from dev to prod; settle the three horror rule disagreements.
- **Courtroom and Shorts on their channels (prod & dev)**: slim `v1-windows-desktop` (55 MB) and `v1-shorts-blur-bars` (14 MB) with `remove_effect_files` on dev then prod; resolve Shorts' `final-pass` lesson beside the global frame-by-frame lesson on prod.
- **Daily Interrogation prod cleanup**: ask the 1957 murder script's chat on prod to `forget` `watermarks-zoom`, and run Retry speaker checks on the "Helpful" Mom script (`2d7c84ff`).
- **Cuffed & Caught's cleanup**: check a fresh render on prod after the strip-stacking fix.
- **Once every Mac is past nightly-97**:
  - Delete `wakeWhatPasses` and `carryOnOlder` (`serve.ts`, `script.ts`, `seams.ts`, `writer/missing.ts`), `ChooseRecordings.tsx` (`too_much`/`failed_recordings`), and `writer/missing.ts`'s `.missing-here` reader.
  - Remove `"Ready for changes"` dead code (`reviews.ts` `resumeShareJob`, Script mode's `ready` field on `review` jobs, relay allowlist `reviews:takeFix`/`declineFix`/`fixProgress`, and `accounts` cloud `reviewPage:requestFix`/`cancelFix`/`remove`).
  - Retire the lessons inbox (`edit:listLessons`/`noteLesson`/`closeLesson` in `accounts` and the relay, then the `editLessons` table). Before dropping it, verify the current workflow covers the two open courtroom lessons: speaker labels on white uppercase subtitles, and matching audio mutes to starred words in sound-only footage.
- **Cloudflare R2 & footage sweep**:
  - Transient-prefix lifecycle rules are live in dev and prod. Audit remaining orphan objects before deleting them.
  - Turn on `footage:sweep` in the `accounts` repo (`convex/footage.ts` `SWEEP = { clear: false }`) once every Mac can restore archived footage.
  - Decide whether R2 footage nobody has read in 14 days is deleted: the relay keeps each object's last read since its first deploy with `footage_use.ts`; read `edit footage idle` two weeks after that. Only a report until then.
- **CLI tables that read well at any width (`cli_client.ts` `table`, every `edit` list)**: `edit projects` on an 80-column terminal wraps each row onto two lines, so it doesn't read as a table (Sphe, Nov 30: "really horrible"). Fit the columns to the terminal's width (truncate names first, drop low-value columns before wrapping, one line per row), show channel names not `ch-…` ids, name this machine one way (not "here" in one row and its full name in another), say what `*` means or drop it, and keep `--json` for scripts. Same care for `machines`, `tasks`, `jobs`, `footage where`.
- **The CLI does what the window does (Sphe, Nov 30: "all of the core things that you do within the window, we need to be able to do as well on the CLI and have ways to pull these things")**: one rule for every command: it works on any project id (short id, prefix, link), on this machine or the farm, shows live progress on a TTY (a bar and what it's on; `--json` lines otherwise), and anything it makes lands in `--out <dir>` (default a fresh temp folder) with each path printed so it can be opened or read straight away. Missing today:
  - **Frames**: `edit frames <id> <from>-<to> [--every N]` (a folder of PNGs) and `edit frames <id> --all`; `edit frame` (one frame) and `edit sheet` (a contact sheet) are there (`cli_tool.ts`, `-o <file|dir/>`).
  - **Clips and exports**: `edit clip <id> <from>-<to>` (that stretch as an MP4, chunks reused), `edit export <id> --out <dir> --wait` with progress, then the file pulled here when it ran on another machine.
  - **Thumbnails**: `edit thumbs`, `edit thumb new "<idea>" [--project <id>]`, `edit thumb <id> "<instruction>"`, `edit thumb <id> save [--out]`; the server has the routes (`/api/thumbnails`, `/{id}/chat`), the thumbnails' agent isn't among `edit tool`'s tools. As farm tasks too.
  - **The rest of the window**: import (Drive/links/files), review links and their notes, subtitles/captions, blurs, script mode, ideas; list what the window does, and give each core action a command or a clear `edit do` path, and its output a place to pull it from.
- **Boat cluster, once boat's $20 plan is paid**: once the farm's deploy below is live, run the steps at the top of `scripts/boat-farm.ts` (`setup` with its one device-code approval, `on`), then an export with every Mac busy, and a kick. Tested with the CLI mocked only (`test/boat.test.ts`); unproven against boat: an env-scoped API key forking (`boat api-key create --env`, else a full-sandbox key on the head), `boat` on the head's PATH, `--network allow` reaching R2, and `boat push` of the head's Edit onto an older worker.

- **Render farm's chunks (`export_farm.ts`)**:
  - The relay's `WRITABLE` has `edit/render-chunks/` and `edit/farm-snapshots/` (apps/relay/src/authz.ts): deploy the dev relay to try it as a non-admin; prod gets it with the next nightly. Admins write there already.
  - Check `sw-x264`'s `veryfast` (`export::SW_X264_PRESET`) on real footage against `medium`; it's in every shared chunk's key.
  - Prove on a Mac: a split export of a channel with a watermark matches its local export (the watermark over the story, same chunk keys); and a Share after an idle pre-render joins mostly cached chunks; a plain export's time and quality as before (`export_bench`).

- **The farm (`apps/server/src/farm/`, accounts `convex/editFarm.ts`)**: deploy from the accounts `farm` branch (machines, queue, boat's slots, kick ending a machine's sign-in), in this order: Convex (`bun run mamagi:deploy`), then the Worker (`bun run deploy`; Edit's access tokens become 10 minutes; Worker before Convex would break every Edit sign-in), then the nightly. Then on two signed-in Macs: `edit export <id>` lands on the free one, a closed lid sends its task to the other within ~2 min, `edit task <id> cancel` stops it there at once, `edit on <mac> tasks` answers; kick a test Mac and see it signed out within ~11 minutes and refused at sign-in until `edit machine <name> unkick`.

## Deeper engineering (architectural / profiling)

- **Signed-in startup freeze (3–8 s)**: profile a signed-in prod home to find what still blocks startup now that change logs load lazily.
- **Native renders & heavy server load**: investigate the 222-min heap/GC stall under four concurrent Cuffed & Caught renders (hourly heap logging is now live in `cache_cleanup.ts`); move native renders (`effect_beneath`, exports) off loopback `/api/cloud/preview` to read local copies or R2 directly; move map 3D tile serving off the main server thread.
- **Shared cloud export records**: export records are still per-computer, so deleting a link from another Mac can take the only cloud copy of an export recorded elsewhere.
- **Unify fetch paths**: `footageToDisk` and `footageToCloud` (`script.ts`), `cutsBetterHere`/`wholeHere` (`cloud_media.ts`), and old-path `putHashed` waiting on the registry when offline (mostly retired once `local_first.ts` widens).
- **Effects in WPE WebKit on Linux**: Macs now render effects in the system WebKit (`webkit_page.ts`, `scripts/edit-webkit.swift`; bench Nov 30: ~1.4x faster frames on 10 real effects, same pixels but grain); move Linux's renders off Chrome onto WPE WebKit (headless, WebGL on the GPU) with its own small helper. Skia there vs CoreGraphics on a Mac, so check pixels across machines before mixing renders.
- **The rest of effects in WebKit on a Mac**: the agent's looks stay in Chrome because WebKit drops a thrown error's message from its stack (the runtime says `error.stack`; saying the message too changes `RENDERER`, so every effect renders again) and mutes a no-origin page's load errors to "Script error."; maps stay in Chrome until their WebGL 3D city is tried in WebKit; untagged footage read through WebGL/VideoFrame comes out ~14/255 off Chrome's colours (`effect_pixels.test.ts`).
- **Watermark removal on boat.dev**: once the new watermark removal system settles, run its work on the boat.dev machines alongside exports (held back on purpose, Nov 30).
- **Text removal & legacy subtitles**: ARRESTFLIX bottom mark, short "No" and glitch-transition subtitle blur coverage; partial 62–87% watermark blur ghosts; migrating pre-Nov-18 agent-coded subtitle graphics to `in_video` subtitles.

## For Sphe to decide

- **Akwe Pro Bold licence**: buy Desktop (and confirm App) licence from ROHH / Fontspring (`crates/edit-render/fonts/AkwePro-Bold.otf`).
- **Channel editing defaults**: decide whether new edits on Courtroom, Horror and InternetJanitor should use the Courtroom, Horror and Commentary editing presets respectively. The channel's Kind of video setting controls which edit defaults and add-ons apply.
