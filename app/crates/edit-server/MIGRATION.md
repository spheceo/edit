# Bun server → `edit-server` (temporary tracker; delete with `apps/server`)

The goal is one multi-threaded Rust binary, later merged into `edit-window`, that replaces `apps/server`:

- 435 `.ts` files, about 181k lines.
- 364 router routes, plus 4 tunnel `/remote/*` routes.
- 133 MCP tools.

It keeps the same home folder, the same files, and the same HTTP/JSON contracts. That drops Bun (about 100 MB), the duplicate `edit-core`/`edit-render` binaries, and the N-API JSON hop. `edit-core` and `edit-engine` run in-process.

## How we get there

**No mixed deployment.** The Bun store's live revision is in memory and is read synchronously by about 100 modules. Two servers can't share a home, and a route-level proxy would split ownership of the project state.

- The Rust server is built alongside the Bun one and tested on its own homes: temp dirs in tests, and `~/.edit-trials` for trials.
- It is cut over in one step (Slice 10) once every slice below is done.
- `server.lock` keeps two servers off one home.

**Each slice brings over the whole of an area:**
- its routes and wire contracts;
- its background loops and stores;
- its MCP tools and `edit` subcommands;
- its tests in `crates/edit-server/tests/`.

Each test is ported from `apps/server/test/` where the Bun suite covers the same area. Parity is checked against the TypeScript source: field order, error texts, status codes.

**Rules for every slice:**
- Never block the async workers: file and engine work goes through `routes::blocking`, long work on threads.
- Every wait names what ends it.
- Tests run on temp homes and never touch `~/.edit` or `~/.edit-dev`.

## Slice 1: foundation (done)

| Area | What came over |
|---|---|
| Config and paths | `Config` (home, port, host, web, token). `~/.edit` / `EDIT_HOME` / `--dev` → `~/.edit-dev`. `.api-token`, `logs/running.json`, `server.lock`, machine name, allowed hosts, `tool()` |
| Guard (`http/host.ts`) | `checkHost`, `checkApiAccess` (header, cookie, `?token=` on media), sibling-loopback CORS and preflight, `secure()` headers, session cookie on HTML |
| HTTP shell | axum router, catch-panic → 500 JSON, compression (gzip/br, ≥1 KB, 200 only, never NDJSON or ranges), 405 + `Allow`, static `apps/web/dist` with SPA fallback and cache headers, 503 when the UI isn't built |
| Bodies | axum's exact 415/413/400/422 texts, routes.ts `field` checks |
| Store (`store.ts`) | load, list (summary cache), create, delete to `projects/deleted/`, atomic writes, `revs/` + `history/`, per-project write locks, `replace`/`update`/`put`, `-0` reading, test marks |
| Change log (`changes.ts`) | `projects/changes/<id>.jsonl`, undo by revs, `back_to`, or the undo/redo stack |
| Events | `/api/ws` (`?patches=1`, ping 20 s, resync) and the NDJSON feed `/api/events` (hello, kept 15 min / 2,000, beat 15 s) |
| Jobs (`jobs.ts`) | `jobs.json` table: begin, step, settle, end, cancel, pruning, unknown fields kept |
| Engine | lazy `FrameRenderer` for `/frame/{n}`; exports via `export_plan` + `export_file_of` on a thread, with records in `exports.json` |

**Routes:**
- `GET /api/health`
- `GET /api/host/{status,projects,jobs}`, `POST /api/host/jobs/cancel`
- `GET /api/events`, `GET /api/ws`
- `GET|POST /api/projects`
- `GET|PUT|DELETE /api/projects/{id}`
- `GET /api/projects/{id}/frame/{frame}`
- `GET|POST /api/projects/{id}/export`, `POST …/export/cancel`
- `GET …/exports`

**New routes with no TypeScript counterpart** (for agents and the CLI; the page's ⌘Z stays client-side):
- `POST /api/projects/{id}/patch`
- `POST /api/projects/{id}/undo`
- `POST /api/projects/{id}/redo`

**Known differences until later slices:**
- **Revision hash.** The kept `{rev, hash}` uses sha256 here and wyhash in Bun. A file Bun wrote last is one revision on when Rust first reads it. Pages just reload.
- **422 position.** 422 texts lack the trailing ` at line L column C`.
- **Key order.** Objects built with `json!` come out with alphabetical keys. Projects and summaries keep their struct order. serde_json's `preserve_order` would reorder maps across the whole workspace, `edit-core`'s too. JSON clients don't care, but a byte-for-byte golden test would.
- **WebSocket compression.** There is no permessage-deflate (tungstenite has none). The page uses `?patches=1`, so saves are small anyway.
- **`/api/host/status`.** Sign-in, host mode, tunnel, memory record, cache and heavy entries are honest defaults (S2, S4, S5).
- **`/api/health`.** `busy` lists running exports only (S2).
- **Projects.** `POST /api/projects` with `channel` → 501, and there is no kinds gating (S4). GET doesn't ensure media previews (S3). DELETE doesn't touch the cloud (S5). Save-time house rules aren't applied (S2/S4).
- **Exports.** Missing until S3:
  - the encoder queue and capacity;
  - waiting for graphics and maps;
  - the missing-footage check;
  - `export-maps/` and `fresh_fps`;
  - restoring the last export from the cloud for chunk reuse;
  - watermark, language, Drive and share options;
  - `retry`;
  - resuming after a restart (a row cut short stays `running` until S2's resumer).
- **Frames.** No live-drawn effects (S6c) and no cloud stills restore (S5).
- **Feed.** No `events.progress` lines. The store → feed bridge covers exports only (S2).
- **UI files.** Served from disk in dev; built into the binaries that ship with `--features embed-web` (S10a).

## Slices 2..10

Each slice says what comes over. `apps/server/src/` file names are given so a delegate can read the source directly.

### S2 — Platform (done: S2a + S2b)

**Jobs**
- `jobs.ts` runner: 30 s beat, `cutShortUnowned`, `still()` at 15 min, wake on due, `held-work.json`, `restart.json`, `endedListeners`.
- The one resumer at start (`serve.ts resumeJobs`).
- The export resumer, which finishes S1's cut-short rows.

**Waits and events**
- `/api/wait` and `/api/watches*` (`waits.ts`, `watches.json`, look every 10 s, local-only guard).
- The store → feed bridge for every event type, and `events.progress`.

**Logs and diagnostics**
- Logs: `diag` rotation, `logs/timings.jsonl` (`trace.ts`, 16 MB × 5), `/api/logs`, `/api/logs/reveal`, `/api/host/logs`.
- Diagnostics: `/api/diagnostics*`, `/api/trace/*`, `/api/reports*` (local side).

**Shell routes**
- `/fonts/{file}` (`bundledFont`), `/api/setup`, `/api/access`.
- `/api/window/next` (25 s long poll), `/api/notifications/reopen`, `/api/presence`, `/api/memory*`.
- `/api/host/{mode,stop,open,cache,cache/clean}`.

**Machine watching and cleanup**
- `headroom.ts` (load, memory, power, GPU), `awake.ts` (caffeinate / systemd-inhibit), `memory_record.ts`.
- `cache_cleanup.ts` + `ledger.ts` (count at 30 s, clean at 10 min, then hourly).

**HTTP and process helpers**
- `http/files.ts` ranges: one range, 206/416/304, HEAD.
- `folder_access.ts`: 503 + `Retry-After` while macOS asks.
- Subprocess helpers (`tools.ts`, `isolate.ts`): process groups, kill on drop, `systemd-run` on Linux, low priority.

**Store parity**
- The pure house rules: `enforceOneLine`, pointers, `aboveBlurs`, `cleanStrips`, `soundRoom`, `cleanedSound`.
- `projects/kept/`, history on conflict.
- `promote/test/show/hide`, `reset`, `notes`, `first-prompt` queue, `seen`, `later` (local side), `background` registry.

**Hashing**
- A wyhash function bit-compatible with `Bun.hash`. It's baked into R2 keys: `cloud_media.ts:1521`, `posts.ts:72`, `links.ts`, `store.ts:1007`.

S2 can be split across two delegates: S2a (jobs, waits, logs and trace) and S2b (HTTP platform, shell routes, host routes, house rules).

### S3 — Media, playback, export (done: S3a + S3b)

**Media and import**
- `media.ts`: probe, previews, light previews, thumbs, peaks, analysis warmers (censor, loudness, faces, seats, screen text).
- `GET /api/projects/{id}/media/{media}/{kind}`, `/native-sources`, `/media-status`.
- Local import and `upload`: streaming, no body limit, 100 GiB `size` check, `uploads.ts` conversions.
- `missing_media.ts`, `footage_ready`, `timeline_media`, library (`/api/library`, music/sfx), stills.

**Playback**
- `playback_render.ts` + `playback_stream.ts`: HLS `live.m3u8` / `hls/{rev}/{key}`, segments, sound, `playback.mp4`, `file`, `sections`.
- 503 `Retry-After: 1` for a chunk not ready yet; 410 for a stale revision.
- `playback_ready`/`warm`, `storyboard`, `POST /frames`.

**Exports**
- The full registry (`exports.ts`, `export_steps.ts`, `export_capacity.ts`, `export_speeds.ts`): queue, stall watchdog, chunk reuse and `excerpts`, `export-maps/`, `retry`, `exports/{file,delete,copy}`.
- `/api/exports/{activity,folder,file,list,viewed}`, `/api/storage/exports*`, `export-ranges` (`ranges.ts`).

**Clean**
- `clean.ts` via the `edit-clean` crate (6 routes).
- Smooth slow motion (`rife-ncnn-vulkan`).

**MCP tools that are engine-only, to be registered in S6a:**
- render_frame, contact_sheet, still_frame, look_at_media, export, wait
- clean_detect, clean_footage
- measure_audio, set_loudness, level_footage, voice_polish, listen, media_masks, smooth_slow_motion
- list_library, add_from_library

### S4 — Accounts, relay, channels (done)

| Area | What came over |
|---|---|
| Accounts (`accounts.rs`, `keychain.rs`) | PKCE (S256) and `state`, `GET /callback`, RFC 8628 device code, renewal 5 min early (and in the last 30 s), rotation under `renew_gate` + `<home>/.sign-in.lock`, `invalid_grant` once more then compare-and-delete, retries 15 s ×3 then 60 s (Retry-After honoured), revoke on sign-out. Keychain on signed macOS builds (edit-engine's Security calls), the home's `sign-in.json` elsewhere |
| Relay (`relay.rs`, `service.rs`) | reqwest + rustls, bearer, one renewal on 401, the 503 "couldn't check your sign-in" waited out (90 s, one wait for all), reach and `/health` |
| Cloud (`cloud.rs`) | R2 presign/head/list/delete/copy, single PUT or multipart (16 MiB parts, 8 at once, 4 tries 2/4/8 s), resumable from 32 MiB with Bun's journal format in `uploads/`, the 1 KB/s-for-60 s stall rule, ranged downloads via `.partial` + `.etag` (If-Range), Convex query (3 tries) / mutation / action |
| Kinds (`kinds.rs`, `store.rs`) | `may_work`/`may_start`/`may_channel`, `store.visible` filtering, `unavailable` → 403 on read/delete, `refusal_of` on every save, `starting_on` for a channel's first save, `created_by` |
| Channels (`channels.rs`, `channel_marks.rs`, `routes/channels.rs`) | `/api/channels*`, `/api/groups*`, `/api/watermarks`, watermark file/upload/preview, `POST /api/projects` with a channel, `/api/projects/{id}/prepare`, moving an edit onto a channel |
| Also | `/api/seen`, `/api/later` (cloud side), `/api/avatar`, `/api/youtube/{sign-in,sign-in/check,waiting}` (Chrome's cookie names via rusqlite on a copy), the map tiles proxy (`map_tiles.rs`, unmounted) |

S1's "Projects: `POST /api/projects` with `channel` → 501, no kinds gating" no longer holds.

**Known differences until later slices:**
- **Host status.** `/api/host/status`'s sign-in fields stay S2b's to fill from `app.accounts.status()`.
- **Add-ons.** None yet: every channel makes long form, `addons` is `[]`, and the taught lessons' text isn't read.
- **Tracing.** No per-line pacing or trace spans around relay and Convex calls; desktop notices and focusing the window after a sign-in are logged only.
- **yt-dlp.** Found (`EDIT_YTDLP`, `<home>/bin/yt-dlp`, PATH), never downloaded or freshened, and the bundled quickjs isn't looked for; `/api/youtube/waiting` is always `null` until the downloads move (S5).
- **Done.** Marking a Trello card done doesn't follow it on the board.
- **Watermark preview.** Draws the mark over the whole project, not story spans; the default frame is 10 s in, and the in-story header is left out.
- **Prepare/convert.** Skips the local Writer script read (asks the cloud's `writer:getScript`), the cloud lock (`mayWrite`, S5) and opening the agent's new conversation (S6b).
- **Map tiles.** `map_tiles::forward_tiles` is ready; mounting `/api/maps/tiles/*` is S6c's.

### S5 — Cloud sync and collaboration (done: S5a + S5b)

- **Projects:** `cloud_projects.ts`.
  - 2-minute lock lease renewed every 15 s; push/pull loop; takeover, backfill and release.
  - Routes: `/api/cloud/*`, `/api/projects/status`.
  - `cloud.json`, `cloud/projects.json`.
- **Media:** `cloud_media.ts`.
  - originals, proxies, excerpts and analysis;
  - the loopback reader, now an axum route (`/api/cloud/reader/*`);
  - `/api/cloud/preview`;
  - `cloud_blocks.ts` 2 MiB block cache;
  - the hashes and no-footage registries.
- **Archive and footage:** `archive.ts` and restore; footage `where/pull/evict/idle/held`; `footage_map`; `old_copies`.
- **Sync:** `chat_sync`, `effect_cloud`, `research_cloud`.
- **Team presence:** `machines_line.ts` websocket + `team_feed.ts` (ping `team: true`).
- **Reviews and Drive:**
  - Reviews and shares: `reviews.ts`, `/share`, `/review*`, `exports/{cloud,fetch,drive}`.
  - Drive: `drive.ts`, `drive_import.ts`, `import-drive`.
- **Reports and updates:**
  - Reports and remote support: `log_ship`, `problem_reports`, `remote_actions`.
  - `update.ts` self-update.
- **Tunnel (`tunnel.ts`):**
  - pinned `cloudflared` child;
  - a door listener with RS256 JWT / JWKS (audience `edit`) and a 12 h door cookie;
  - `/remote/{hello,session,diagnostics,logs,admin}`.

### S6a — MCP server and the editing model (done: S6a-1..5 — `/mcp`, scoped MCP, 133-tool catalog, `edit_tools`/`edit_plan`/history/engine/transcription/subtitles/speaker-captions/framing/track/extend_clip/music-removal/voices/languages/watch/reviews/teaching/library/effect-tools)

- **MCP server (`mcp/`):**
  - JSON-RPC over `POST /mcp`: batches, 202 for notifications, `Mcp-Session-Id` (the newest 500), versions 2024-11-05 … 2025-11-25.
  - `?project=` / `?by=edit`.
  - `tools.json` (133 tools), with `_meta.anthropic/alwaysLoad` false except the 15 core tools.
  - The `edit_project` prompt.
  - `mcp/scoped.ts` per-token servers.
- **Editing logic:**
  - `edit_tools.ts` (30 tools).
  - `edit_plan.ts` (transactional plan apply; the pure parts belong in `edit-core`), `edit_review.ts`.
  - `captions.ts`, `subtitles.ts`, `captions_tools`, `subtitles_tools`, `faces`, `framing`, `cutin`.
  - `changes.ts` tools `edit_history` / `undo_changes`, reusing S1's log.
  - `ranges`, `reframe`, `addon_tools`, `agent_reports`, `reset`, `channel_uses`.
- **Relay-backed audio and speech:** `transcribe.ts` (Scribe), `voices.ts`, `voice.ts`, `music_removal.ts`, `languages.ts`, `watch.ts`.

### S6b — The in-app agent (done: Claude Code `stream-json`, turns/chat/queue/steer/pause/resume/slots/first-prompt, `/api/agent*`, `/api/models`, `/api/host/agents`, `chat-pictures`, `new_chat`, session pruning)

**Running Claude Code**
- `agent.ts` drives the user's `claude` binary. The Node-only Agent SDK is replaced by its wire protocol: `claude -p --input-format stream-json --output-format stream-json --verbose`, plus `--mcp-config` (pointing at `/mcp?project=<id>&by=edit`), `--permission-mode dontAsk`, `--resume <thread>`, and allowed and disallowed tools.
- `claude.ts` helpers.

**Turns and chat**
- Turn jobs and their resume; `turn_status`, `busy`.
- Chat file, queue, steer, pause and resume, slots (one per 8 GB, at most 4), plan limit and usage, first-prompt.
- `agent_sessions` pruning.
- `/api/agent*`, `/api/models`, `/api/projects/{id}/agent*`, `chat-pictures`, `/api/host/agents`.

**CLI fix**
- `edit do`: `cli.ts:482` posts to `/agent/send`, which no server has. Point it at `POST /api/projects/{id}/agent`.

### S6c — Coded effects and headless Chrome (done: `edit-webkit`, native `fast_effect`, Chrome fallback, live `/frame/{n}`, `/v1/3dtiles/*`, 7 core effect tools; remaining 12 teaching/library/input tools wire in S6a)

- **Chrome:** `chrome_devtools.ts` (headless shell fetched to `<home>/bin`, DevTools over pipes on fds 3/4), `browser_slots`, `frame_capture` (`edit capture-frames`).
- **Effects (`effects.ts`):**
  - `effects/{cancel,render}`;
  - `/api/effects/{key}/{*rest}`, where the key is random per start and exempt from host and token checks;
  - render keys, `fs` watch of each project's effects folder;
  - `effect_runtime.html`, `effect_watch.html`, `effect_map.html` + `map_glow.html` (embedded);
  - `/v1/3dtiles/*` forwarding.
- **Other Chrome and WebKit callers:**
  - `webkit_page.ts`: the macOS Swift helper and the GTK helper;
  - `evidence_capture.ts`;
  - live-drawn frames for `/frame/{n}` (S1's gap).
- **Effect MCP tools:** `effect_tools.ts` (19 tools) and the library (`agent_library.ts`, skills).

### S7 — Script mode, the Writer (done: S7a + S7b — store, cloud sync/locks, streamed R2, speech/YouTube/Trello/Docs, writer agent turns, `/mcp/writer*`, 21 `script_tools`, handoff, auto-edit, import runner, `reset_edit`)

**Scope:** `script/` (65 files, 24.6k lines); `script.ts`, `script_sync.ts`, `script_pull.ts`, `script_tools.ts` (21 tools), `writer_handoff.ts`, `writer_auto_edit.ts`; 79 routes under `/api/writer/*`, `/api/scripts/preview` and `/api/projects/{id}/{script,research,…}`.

**Writer MCP servers:** `/mcp/writer/{token}`, `/mcp/writer-turn/{token}`.

**Writer services**
- Cloud and locks: `script/cloud.ts` (sync 3 s / pull 120 s / full 30 min), `locks.ts`, `storage.ts` rounds.
- Footage: `streamed.ts` (footage straight to R2).
- Transcription: Apple speech through the `edit-speech` helper, then Scribe.
- Sources and integrations: yt-dlp, Trello, Google Docs.

### S8 — Ideas and Thumbnails (done: ~41 routes, `/mcp/ideas/{token}` & `/mcp/thumbnails/{token}`, OpenArt relay, renderer & macOS cutout, frames `video.mp4` exemption)

- **Ideas:** `ideas/` (20 routes, `/mcp/ideas/{token}`). The `/api/ideas/frames/{token}/video.mp4` forwarder is read by FFmpeg without a token, so it must be exempt from the token check; Bun may have this bug today.
- **Thumbnails:** `thumbnails/` (21 routes, `/mcp/thumbnails/{token}`). Covers OpenArt MCP through the relay, Chrome rendering of `/api/thumbnails/renderer`, and `subjectCutout`.

### S9 — The `edit` command in Rust (done: `crates/edit-cli`, 63 tests; launcher/update/app/support/cloud wired in S10a)

- **Client and dispatch:**
  - `cli.ts` + 30 `cli_*.ts` as a clap binary.
  - `cli_client.ts` contracts: `logs/running.json`, the token header, auto-starting a headless server.
- **Offline commands:** standalone `clean`, `logs/timeline/timings` readers, `update`, `cloud`, `launcher`, `version`.
- **Fixes:** drop or implement the help-only `machines/machine/on/tasks`.
- **Order:** each subcommand lands when its slice's routes do. The client code doesn't depend on the server crate.

### S10 — The window takes the server in; Bun goes (needs all)

**S10a (done):**
- **Window:** `edit-window` serves inside itself (`src/serving.rs`: `edit_server::serve` on a runtime of its own thread, no child process), stopped in place on Quit; `edit stop` closes it; an update it installed opens the new app. `--url` stays for remote use. Its binary is also the Mac's server program: `edit-window serve|cloud|update|support|launcher|--version` (`src/commands.rs`).
- **Static files:** the UI is built in with `--features embed-web` (`build.rs`, `http/assets.rs`); without it (dev, tests) it's served from `apps/web/dist`.
- **`edit`:** `serve`, `start`, `app`, `launcher`, `cloud`, `update`, `support` (`crates/edit-cli/src/commands/program.rs`); the command still links no engine, GPU or TLS.
- **Build, release, CI:** Justfile `serve`, `app`, `dev`, `dev-server` (`--bun` for the TypeScript one), `trial-server`, `bundle`, `release`, `serve-build`, `check` (`check-server` runs the server's tests in parts); `scripts/build-release.sh`, `package-app.sh`, `release.yml` (Mac: `edit` + `edit-window` + tools, Edit.app around them; Linux: `edit` + `edit-server` + tools + `rife/`), `check.yml`, `engine-cache.yml` (the release's dependencies), `scripts/acceptance.ts` on the Rust server.
- **Teardown:** the frame renderer's `stop` waits for its thread to let the GPU go (Linux's NVIDIA driver crashed at exit otherwise).

**Host, files and remote (done):** `folders.rs` (`/api/fs*`), `local_files.rs` (`/api/files/{save,reveal}`), `project_state.rs` (`/api/host/{projects/{id}/{state,answer,feedback},inflight,note-project,review-project,writer-scripts*}`), `take_voice.rs` (`…/narration`), `teaching_read.rs` (`…/chat`, `/api/host/lessons*`, `…/lessons/check`); `remote_cli.rs` is `edit remote` and `app/scripts/remote.ts` (no Bun server).

**S10b (left):**
- The effect pages (`apps/server/src/effect_*.html`, `map_glow.html`) and `mcp/tools.json` move into this crate (they're `include_str!`ed from `apps/server` now).
- **Cutover:** the first Rust nightly; the by-hand Mac checks (AGENTS.md) pass. Then delete `apps/server`, the `edit-native` addon and their recipes (`native*`, `check-app`, `check-ts`, `check-tests`).
- **Docs:** AGENTS.md's command lines (`just native`, the acceptance run's server) are updated, with permission.
- Still the Bun server's alone: `/api/host/status`'s host, service, window and bundle, and the machine-wide heavy-work budget (`scheduler.ts`: `heavy.used`/`budget`, which `edit status` leaves out until then); Linux's `/api/notifications/reopen`. `ffprobe` has no shipped `edit-ffprobe`: the one on PATH (reviews, script import, Writer's media).

## Order and parallel waves (Opus 5.5 delegates)

| Wave | Slices | Delegates |
|---|---|---|
| 1 | S2 (or S2a ∥ S2b) | 1–2 |
| 2 | S3 ∥ S4 ∥ S9 (client side) | 3 |
| 3 | S5 ∥ S6a ∥ S6c | 3 |
| 4 | S6b | 1 |
| 5 | S7 ∥ S8 | 2 |
| 6 | S10 | 1 |

**Shared files where parallel delegates touch each other's work:**
- `App` in `lib.rs` (one field each);
- `routes/mod.rs` (one `merge` line each);
- `Cargo.toml` dependencies;
- this file.

Each delegate keeps to its own `routes/<area>.rs` and `<area>/` modules and rebases before committing; nothing else is shared.
