---
name: remote-diagnose
description: Diagnose or fix a problem on a teammate's Mac from here via `remote.ts` (list Macs, read cloud logs/reports/crashes, ask read-only questions, and only when asked, unstick, restart, update, or run remote control). Use when Sphe or a teammate reports something going wrong on another computer.
---

# Diagnosing a teammate's Mac

Run `app/apps/server/scripts/remote.ts` from `app/`. It uses the admin signed in to `~/.edit-dev` (`--home` to override) against prod relay (`--dev` targets dev). Live commands talk directly over each machine's Cloudflare Tunnel (`https://edit-….spheceo.com`); offline commands read R2 cloud logs/reports/crashes. Output is saved under `/tmp/edit-remote/`.

## Read-only (preferred)
```sh
bun apps/server/scripts/remote.ts devices                                 # all Macs: online state, build, tunnel hostname
bun apps/server/scripts/remote.ts latest [mac]                            # "needs attention" summary, or one Mac's full latest report
bun apps/server/scripts/remote.ts logs <mac> since=6h level=warn          # cloud logs (works with Mac off, 30-day retention; supports grep=, lines=)
bun apps/server/scripts/remote.ts crashes <mac> days=7                    # macOS crash reports & unexpected stops
bun apps/server/scripts/remote.ts reports [days]                          # agent-filed error reports (~3,000 log lines each)
bun apps/server/scripts/remote.ts diagnostics <mac>                       # instant live diagnostics over Cloudflare Tunnel
bun apps/server/scripts/remote.ts live-logs <mac> since=2h grep=export    # instant live log slice over tunnel
bun apps/server/scripts/remote.ts call <mac> GET /api/projects/<id>/...   # direct read-only GET against their local server
```

## Actions & remote control (ask Sphe first unless requested)
```sh
bun apps/server/scripts/remote.ts say <mac> <message>                     # show a notice on their screen
bun apps/server/scripts/remote.ts unstick <mac>                           # retry syncs/imports, stop stale agent turns, clean full cache
bun apps/server/scripts/remote.ts restart <mac> [--now] [--hold <kinds>]  # restart Edit (in-flight work resumes unless held)
bun apps/server/scripts/remote.ts update <mac> [--hold <kinds>]           # or update-when-idle
bun apps/server/scripts/remote.ts hold <mac> exports,imports              # / release <mac> / open <mac> / resume <mac> <id>
bun apps/server/scripts/remote.ts call <mac> POST /api/... [json]         # direct HTTPS call to any local Edit route
bun apps/server/scripts/remote.ts sh <mac> "<cmd>" --seconds 60           # run shell command (output scrubbed)
```

## Workflow
1. **Cloud first:** check `latest <mac>`, `logs <mac>`, `crashes <mac>`, or `reports` before live tunnel calls — they're instant and work even when the Mac is asleep or Edit is closed.
2. **Ask narrowly:** filter `logs`/`live-logs` with `since=`/`grep=`; widen only if needed.
3. **Ask Sphe before mutating:** read-only `diagnostics`, `live-logs`, `call … GET`, read-only `sh`, and `open` are safe; get approval before `unstick`, `restart`, `update`, `hold`, or mutating `call`/`sh`.
4. **Fix in code:** end every diagnosis with a product fix and test, not hand-edits on their machine.
