---
name: remote-diagnose
description: Diagnose or fix a problem on a teammate's Mac from here via `remote.ts` (list Macs, read cloud logs/reports/crashes, ask read-only questions, and only when asked, unstick, restart, update, or run remote control). Use when Sphe or a teammate reports something going wrong on another computer.
---

# Diagnosing a teammate's Mac

Run `app/apps/server/scripts/remote.ts` from `app/`. It uses the admin signed in to `~/.edit-dev` (`--home` to override) against prod Convex/relay (no local Edit needed; `--dev` targets dev). Any substring of a Mac's name matches (`devices` lists them). Output is saved under `/tmp/edit-remote/`.

## Read-only (preferred)
```sh
bun apps/server/scripts/remote.ts devices                                 # all Macs: build, uptime, last report
bun apps/server/scripts/remote.ts latest [mac]                            # "needs attention" summary, or one Mac's full latest report
bun apps/server/scripts/remote.ts logs <mac> since=6h level=warn          # cloud logs (works with Mac off, 30-day retention; supports grep=, lines=)
bun apps/server/scripts/remote.ts crashes <mac> days=7                    # macOS crash reports & unexpected stops
bun apps/server/scripts/remote.ts reports [days]                          # agent-filed error reports (~3,000 log lines each)
bun apps/server/scripts/remote.ts ask <mac> help                          # list all live read-only questions
bun apps/server/scripts/remote.ts ask <mac> log since=2h grep=export      # live log slice (needs Mac on + Edit open)
bun apps/server/scripts/remote.ts ask <mac> work                          # active jobs, uploads, imports, agent turns
bun apps/server/scripts/remote.ts ask <mac> cpu                           # threads, event loop, JS heap
bun apps/server/scripts/remote.ts ask <mac> project <id>                  # project state
bun apps/server/scripts/remote.ts ask <mac> get /api/projects/<id>/...    # read-only GET against their local server
bun apps/server/scripts/remote.ts ask <mac> usage hours=48                # Claude plan meter vs Edit & local Claude Code usage
bun apps/server/scripts/remote.ts history <mac>                           # sent commands and status
```

## Actions & remote control (ask Sphe first unless requested)
```sh
bun apps/server/scripts/remote.ts help <mac> <reason>                     # show live dialog over their Edit while working
bun apps/server/scripts/remote.ts help <mac> end <summary>                # close dialog
bun apps/server/scripts/remote.ts say <mac> <message>                     # show a notice on their screen
bun apps/server/scripts/remote.ts unstick <mac>                           # retry syncs/imports, stop stale agent turns, clean full cache
bun apps/server/scripts/remote.ts restart <mac> [--now] [--hold <kinds>]  # restart Edit (in-flight work resumes unless held)
bun apps/server/scripts/remote.ts update <mac> --now                      # or update-when-idle
bun apps/server/scripts/remote.ts hold <mac> exports,imports              # / release <mac> / open <mac> / resume <id>
bun apps/server/scripts/remote.ts call <mac> POST /api/...                # call any local Edit route (GET is read-only)
bun apps/server/scripts/remote.ts agent <mac> <project> <message>         # send message to a project's agent
bun apps/server/scripts/remote.ts sh <mac> "<cmd>" --seconds 60           # run shell command (output scrubbed)
```

## Workflow
1. **Cloud first:** check `latest <mac>`, `logs <mac>`, `crashes <mac>`, or `reports` before `ask` — they're instant and work even when the Mac is asleep or Edit is closed.
2. **Ask narrowly:** filter `log` with `since=`/`grep=`; widen only if needed. Live commands need Edit open and wait up to `--wait` (default 180 s).
3. **Ask Sphe before mutating:** read-only `ask`, `call … GET`, read-only `sh`, and `open` are safe; get approval before `unstick`, `restart`, `update`, `hold`, or mutating `call`/`sh`/`agent`. If the teammate is at their Mac, wrap changes in `help` … `help end`.
4. **Fix in code:** end every diagnosis with a product fix and test, not hand-edits on their machine. New read-only questions go in `remote_ask.ts` (tested in `test/remote_ask.test.ts` and tried with `--dev`).
