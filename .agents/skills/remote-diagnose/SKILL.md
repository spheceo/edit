---
name: remote-diagnose
description: Diagnose or fix a problem on a teammate's Mac from here via `remote.ts` (list Macs, read cloud logs/reports/crashes, ask read-only questions, and only when asked, unstick, restart, update, or run remote control). Use when Sphe or a teammate reports something going wrong on another computer.
---

# Diagnosing a teammate's Mac

Run `app/scripts/remote.ts` from `app/` (it runs the server program's `remote` command, `crates/edit-server/src/remote_cli.rs`, through cargo, or the built `edit-server` that `EDIT_SERVER` names; `edit remote …` is the same). It uses the admin signed in to `~/.edit-dev` (`--home` to override) against prod relay (`--dev` targets dev). Live commands talk directly over each machine's Cloudflare Tunnel (`https://edit-….spheceo.com`); offline commands read R2 cloud logs/reports/crashes. Output is saved under `<temp>/edit-remote/` (`$TMPDIR`, usually `/tmp`).

## Read-only (preferred)
```sh
bun scripts/remote.ts devices                                 # all Macs: online state, build, and its address or why it can't be reached
bun scripts/remote.ts latest [mac]                            # "needs attention" summary, or one Mac's full latest report
bun scripts/remote.ts logs <mac> since=6h level=warn          # cloud logs (works with Mac off, 30-day retention; supports grep=, lines=)
bun scripts/remote.ts crashes <mac> days=7                    # crash reports of Edit's own programs & unexpected stops
bun scripts/remote.ts reports [days]                          # agent-filed error reports (~3,000 log lines each)
bun scripts/remote.ts diagnostics <mac>                       # instant live diagnostics over Cloudflare Tunnel
bun scripts/remote.ts live-logs <mac> since=2h grep=export    # instant live log slice over tunnel
bun scripts/remote.ts call <mac> GET /api/projects/<id>/...   # direct read-only GET against their local server
```

Somebody else's computer answers live commands only while its owner has "Let admins access my computers" on (accounts.spheceo.com; off for a teammate until they turn it on). Each use shows them a notice and goes in their history, by kind, never the command. When it's off, don't look for a way around it: use `latest`, `logs`, `crashes` and `reports`, which need no access, or have Sphe ask them to turn it on.

What a computer sends says what Edit was doing and nothing else of it (`diag::for_team`): a file outside Edit's folders reads `[path].mp4`, an address `<url>`, a secret `[redacted]`; other apps are one total of memory, and when someone last used the computer is never said ("Edit is in use" when that's why something waits). Go by project, script and job ids. Everything sent is deleted after 30 days, the latest report of a computer that's been off that long too.

## Actions & remote control (ask Sphe first unless requested)
```sh
bun scripts/remote.ts say <mac> <message>                     # show a notice on their screen
bun scripts/remote.ts unstick <mac>                           # retry syncs/imports, stop stale agent turns, clean full cache
bun scripts/remote.ts restart <mac> [--now] [--hold <kinds>]  # restart Edit (in-flight work resumes unless held)
bun scripts/remote.ts update <mac> [--now] [--hold <kinds>]   # restarts once no agent turn or script build runs (--now: at once); or update-when-idle
bun scripts/remote.ts hold <mac> exports,imports              # / release <mac> / open <mac> / resume <mac> <id>
bun scripts/remote.ts call <mac> POST /api/... [json]         # direct HTTPS call to any local Edit route
bun scripts/remote.ts sh <mac> "<cmd>" --seconds 60           # run shell command (output scrubbed)
```

## Workflow
1. **Cloud first:** check `latest <mac>`, `logs <mac>`, `crashes <mac>`, or `reports` before live tunnel calls — they're instant and work even when the Mac is asleep or Edit is closed.
2. **Ask narrowly:** filter `logs`/`live-logs` with `since=`/`grep=`; widen only if needed.
3. **Ask Sphe before mutating:** read-only `diagnostics`, `live-logs`, `call … GET`, read-only `sh`, and `open` are safe; get approval before `unstick`, `restart`, `update`, `hold`, or mutating `call`/`sh`.
4. **Fix in code:** end every diagnosis with a product fix and test, not hand-edits on their machine.
