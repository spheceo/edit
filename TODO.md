# To do

The one list of work that isn't done. An item is deleted from this file when it's done. Paths are relative to `app/`.

## Real-Mac & live checks (no code)

- **Footage local while a project is in work (`local_first.ts`)**: verify by hand on a Mac (lid close/restart mid-copy or mid-upload, second Mac opening the project, Wi-Fi off, filled test volume, footage with close keyframes, 720p copy during play, lighter agent-look reader limits on M1); then widen `takesLocalMedia` to every new project and retire the old page-player / pieced-proxy layers (`playback_render.ts`, `playback_stream.ts`, `scrub.ts`, `cloud_blocks.ts`, `export_excerpts.ts`, `native_preview.ts` `joined/` and `native2/`).
## Prod ops & follow-ups

- **The old removal's last traces (gone Dec 2)**: once no Mac runs nightly-106 or older (the relay comb's last five nightlies), drop the relay's `/v1/remover/` answer (`apps/relay/src/index.ts`) and `edit/cleaned/` from its `WRITABLE` (`authz.ts`; it limits writes only, so strips already made still play); once every Mac has run a cache pass on a build past it, drop `oldRemoval` (`cache_cleanup.ts`).
- **Slim `v1-windows-desktop` (55 MB, Courtroom) and `v1-shorts-blur-bars` (14 MB, Shorts) in the library, once a nightly has `b660ccd1` and `c8ee0504`**: almost all of each is sample footage. Take it out with `remove_effect_files`, hand the same footage back with `effect_footage` (now the original, not the 720p proxy), check the effect looks the same, keep it; dev then prod. On Dec 3 it stopped at `effect_footage`'s 403 (the API gate, now fixed); the library versions are untouched.
- **Cloudflare R2 & footage sweep** (Dec 3 audit, prod: 2.0 TB, 60 GB of it orphaned):
  - Delete the four dead temp prefixes nobody writes or reads (`edit/exports/results/`, `edit/reviews/tmp/`, `edit/proxies/jobs/`, `edit/exports/manifests/`: 7.1 GB, 47 objects) once Sphe says yes.
  - Turn on `footage:sweep` (accounts `convex/footage.ts` `SWEEP.clear`) once Sphe says yes: its dry run clears 24 Done projects, 79 GB; every Mac (nightly-104 on) restores cleared footage. It sweeps orphaned footage only by project, so the 46 GB of orphaned originals/proxies/excerpts (each with a ready `editMedia` row) need a delete that clears their rows as `footage.ts` `clear` does (`scripts/cloud-sweep.ts --delete` doesn't, and `scripts/r2-audit` needs `convex data --limit 8000` and live scripts' `edit-shared.json` from R2).
  - The idle-footage report (scheduled for Dec 14) decides whether R2 footage nobody has read in 14 days goes.
- **`edit frames`, `edit clip` and `edit thumb` on the farm**: they run on this machine only; `--on <machine>` / `--anywhere` as `edit export` has needs task kinds for them in Convex's `editFarm` (accounts repo, deployed before the nightly) and the worker running them (`farm/run.ts` `execute`), their files put in the cloud for `cli_make.ts` `bringExport` to fetch.
- **Render farm's chunks (`export_farm.ts`)**:
  - Prove on a Mac: a split export of a channel with a watermark matches its local export (the watermark over the story, same chunk keys); and a Share after an idle pre-render joins mostly cached chunks; a plain export's time and quality as before (`export_bench`).

## Deeper engineering (architectural / profiling)

- **Native renders & heavy server load**: investigate the 222-min heap/GC stall under four concurrent Cuffed & Caught renders (hourly heap logging is now live in `cache_cleanup.ts`); move native renders (`effect_beneath`, exports) off loopback `/api/cloud/preview` to read local copies or R2 directly; move map 3D tile serving off the main server thread.
- **Unify fetch paths**: `footageToDisk` and `footageToCloud` (`script.ts`), `cutsBetterHere`/`wholeHere` (`cloud_media.ts`), and old-path `putHashed` waiting on the registry when offline (mostly retired once `local_first.ts` widens).
- **Effects in WPE WebKit on Linux**: Macs now render effects in the system WebKit (`webkit_page.ts`, `scripts/edit-webkit.swift`; bench Nov 30: ~1.4x faster frames on 10 real effects, same pixels but grain); move Linux's renders off Chrome onto WPE WebKit (headless, WebGL on the GPU) with its own small helper. Skia there vs CoreGraphics on a Mac, so check pixels across machines before mixing renders.
- **The rest of effects in WebKit on a Mac**: the agent's looks stay in Chrome because WebKit drops a thrown error's message from its stack (the runtime says `error.stack`; saying the message too changes `RENDERER`, so every effect renders again) and mutes a no-origin page's load errors to "Script error."; maps stay in Chrome until their WebGL 3D city is tried in WebKit; untagged footage read through WebGL/VideoFrame comes out ~14/255 off Chrome's colours (`effect_pixels.test.ts`).
