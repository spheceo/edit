# Moving off Convex: Cloudflare D1 + Durable Objects

The plan for moving Edit's backend (the Convex deployment `unique-shrimp-228`, team `alt/mamagi`) to Cloudflare D1 and
Durable Objects. Delete this file when the move is done. Edit paths are relative to `app/`; Convex paths are in the
accounts repo (`spheceo/accounts`, `convex/`).

## Why

- **Dec 5, 2026:** Convex disabled the deployment for "exceeding the free plan limits". The mamagi team was on the
  free plan; the $20 spending limit and the invoices Sphe pays are on another team. Every function failed:
  `accounts:refresh` answered 500, so no Edit could renew its sign-in, and uploads, voice-overs, downloads, the farm
  and reviews all stopped for about 30 minutes, until the limit was raised.
- **Billing:** Convex charges at irregular times in the month and turns a deployment off at its limit. Cloudflare bills
  monthly in arrears, with at most one mid-cycle "threshold" invoice per account; usage over what's included is billed,
  not cut off (unless we opt into a spending limit, which pauses services, so we leave it off). Budget alerts only email.
- **Cost:** at today's load (~4M calls, ~200K writes a month, under 1 GB) Workers Paid ($5) covers D1 and the Durable
  Objects almost entirely: about **$5–10 a month**.
- **One provider:** the relay, the accounts site and R2 already run on Cloudflare. Removing Convex removes a failure
  domain instead of adding one, and drops a hop from the relay to Convex in eu-west-1.

## First, whatever we decide: stop wasting calls

Usage by function call (Convex dashboard, Dec 5): 3.8M on mamagi, of which:

| Function | Calls | Why so many |
|---|---|---|
| `edit.libraryVersion` | 2.6M (~70%) | see below |
| `edit.libraryVersions` | 119K | `effects.ts` `bringOne` per effect per project open; `effect_tools.ts` |
| `edit.renewLock` | 96K | every 30 s per open project or script (`sync_core.ts` `RENEW_EVERY`) |
| `writer.listScripts` | 91K | up to 1000 scripts with their `files` and `summary` every 120 s (`writer/cloud.ts` `PULL_EVERY_MS`) |
| `reviews.changes` / `reviews.open` | 79K each | polled every 120 s by Edit (`reviews.ts`) and Writer (`writer/reviews.ts`) |

**`edit.libraryVersion` is the agent's teaching.** Every skill the team teaches the in-app agent (a channel's style,
lessons, editing rules) is a library item whose text is in Convex. `agent_library.ts` `refreshSkills` runs at every
agent turn's start, at a project's open, on the channel page, on lane refreshes and while the teaching gate waits, at
most every 30 s per Edit. Each run lists the skills, templates and sounds (3 `listLibrary` calls), then calls
`libraryVersion` once per skill to read its text: skills × Macs × every 30 s of activity came to ~1000 calls a minute on
Dec 5. But the list already gives each item's `latest` version number, and a saved version never changes
(`editLibraryVersions` is never overwritten). So:

- [ ] Keep each skill's text on the Mac, keyed by `(key, n)`, and only ask for versions not held. A new teaching still
  shows at once (its `latest` moves); the rest is never asked again. The same cache serves `effects.ts`,
  `teaching_read.ts`, `lanes.ts` and `fetchInto`. Expected: most of the 2.6M gone.
- [ ] `libraryVersions`: the same cache; only ask for versions past the newest held.
- [ ] `listScripts`: ask only for scripts changed since the last pull (`by_updated`), without `files`/`summary` in the list.
- [ ] Reviews: one `changes` cursor poll, and `open` only when `changes` says something moved.
- [ ] `renewLock` every 30 s for a 120 s lease is fine for now; in a Durable Object it becomes free (see below).

These ship as a normal nightly and lower the bill on any backend.

## What's in Convex today

From the Dec 5 inventory of `convex/`:

- **~38 tables:** 11 for accounts, 3 for the farm, ~24 for the rest. ~180 functions (54 queries, 115 mutations, 2
  actions, 12 internal), ~11,500 lines. No search or vector indexes, no components, no HTTP actions.
- **Callers:**
  - The accounts Worker (`src/store.ts`, `ConvexHttpClient`, `accounts:*` only).
  - The Edit relay (`apps/relay/src/cloud.ts`, `writer_cloud.ts`, `ideas.ts`, `live_channels.ts`, `jobs.ts`): plain
    `fetch` to `/api/{query,mutation,action}` with a service token and a `caller` built from the verified JWT. Almost
    every Edit call goes this way, by function name.
  - The Edit server directly over Convex's WebSocket, only in `farm/convex.ts` and `remote_support.ts`.
  - Outside this repo: Repack's server, the feedback site (`reviewPage`), the Writer desktop app and its writer-relay.
    These have to move too; not inventoried yet.
- **Live subscriptions (only three):** `editFarm:mine` (tasks pushed to a machine), `editFarm:task` (a parent export
  watching its chunks), `editSupport:pending` (remote-support commands pushed to a Mac). Everything else is
  request/response, much of it polled.
- **Convex-specific features:** `ctx.storage` for project bodies (`editProjects.body`); `paginate` (`accounts:auditLog`,
  `edit:sweepUploads`); `ctx.scheduler.runAfter(0)` (`sweepUploads`); a `"use node"` action (`footageSweep.ts`); crons
  `edit:sweepUploads` (daily 02:15 UTC) and `editFarm:sweep` (every minute); `ctx.auth` with `customJwt` (edit, writer,
  feedback) in `editSupport`, `editFarm` and `reviewStore`.
- **Mutations that rely on serializable transactions:** project and script locks (`acquireLock`, `renewLock`,
  `releaseLock`); `commitProject` (lease, `baseRev`/`rev`, stored body swap); `baseRev` checks on
  `writer:commitScript`, `ideas:commit`, `thumbnails:commit`, `saveLibraryVersion` (`n = latest + 1`); the review
  counter `reviewSeq` (`reviewStore.nextSeq`, one hot row per app); review `claim`/`release`; farm `claim` (task +
  machine together, so two machines never take one task), `renew`, `heartbeat`/`finish`/`release` (re-place an
  owner's tasks), `split` (up to 1000 rows), `end` (cascades); support `claim`/`finish`; accounts `refresh` (rotation +
  reuse detection), `pollDevice`, `checkDevice`, `exchangeCode`, `signOutEverywhere`.
- **Data:** small. 6,680 documents on Oct 30 (editMedia 5,919, reviewNotes 330, …) plus newer tables. Large fields:
  ideas/thumbnails `body` and review `meta` up to 512 KB, summaries up to 64 KB, `writerScripts.files` up to 5,000
  entries, farm task `args` up to 64 KB. Footage is all on R2 already.

## Where things go

| Today (Convex) | On Cloudflare |
|---|---|
| Accounts tables, projects, scripts, ideas, thumbnails, reviews and notes, library and versions, channels and groups, media registry, Later/Seen, notes, project sizes, cleanup queue | **D1**, one database per environment (dev/prod, as the relay is split now) |
| `editProjects.body` and other `_storage` files | **R2**, under `edit/projects/<id>/body/<rev>` |
| Project and script locks (`editLocks`) | **One Durable Object per project/script**: the lease in its own SQLite, an alarm to expire it; acquire/renew/release are single-threaded, so no race. `commitProject` asks it for the lease, then writes D1 |
| The farm (`editMachines`, `editTasks`, `editTaskLogs`) | **One Durable Object per owner**: machines, queue and placement in its SQLite (claim, renew, split and end are transactions there); machines hold a hibernating WebSocket to it, which replaces `editFarm:mine`/`task` subscriptions; heartbeats become messages on that socket; `editFarm:sweep` becomes its alarm |
| Remote support (`editSupportCommands`, `writerSupportCommands`) | **One Durable Object per device**: commands pushed down its WebSocket, replacing `editSupport:pending` |
| Review counter (`reviewSeq`) and note claims | **One Durable Object per app**: hands out the next seq; notes themselves in D1 |
| Revision-checked saves (`baseRev`) | D1 conditional `UPDATE … WHERE rev = ?` and check the number of changed rows; no interactive transaction needed |
| Crons | Cron Triggers on the relay (it already has `*/30` and the daily sweep); the farm's sweep as its DO alarm |
| `ctx.auth` / `customJwt` | The relay already verifies the accounts JWT (`apps/relay/src/auth.ts`); DOs get the verified caller from it. Nothing changes at the accounts site |
| `paginate`, `scheduler.runAfter(0)` | SQL `LIMIT`/cursor; a Queue or a DO alarm |

## How the move goes

The relay already answers Edit by Convex function name (`/v1/cloud/convex`). Each function is moved by making the
relay answer that name from D1 or a Durable Object instead of forwarding it, so the Edit app barely changes and every
step can go back.

1. **Ground work:** D1 databases (dev, prod), schema and migrations (`wrangler d1 migrations`), a typed query layer,
   a copy job Convex → D1 per table (export via `npx convex export`), and a check that compares answers from both for
   the same calls on dev.
2. **The library first** (hottest, simplest, read-mostly): `listLibrary`, `libraryVersion(s)`, `saveLibraryVersion`.
3. **Channels, groups, Later/Seen, notes, media registry, project sizes, cleanup.**
4. **Reviews** (with the counter DO), **ideas, thumbnails, Writer scripts.**
5. **Projects and locks** (the lock DO, bodies to R2): needs the most care; run on dev with two Macs editing.
6. **Remote support and the farm** (DOs with WebSockets): the Edit server's `farm/convex.ts` and `remote_support.ts`
   switch from `ConvexClient` to the relay's WebSocket. Needs a Mac trial (split export across two machines).
7. **Accounts last:** the accounts Worker's `store.ts` moves to D1 (sessions, codes, devices, rotation). Its data is
   tiny; the risk is signing everyone out, so the rotation and reuse rules move exactly.
8. **Other callers:** Repack, the feedback site, Writer desktop and writer-relay; then turn Convex off.

Each step: dev first, copy the data, compare, cut over prod in a nightly, keep the Convex path one nightly as a way back.

**Estimate:** 2–3 weeks of careful work for everything in this repo; the other callers on top.

## Risks and downsides

- **No reactive queries.** Only three subscriptions exist, but each pushed update is now ours to send from a DO.
- **No interactive transactions in D1.** Every read-modify-write is one conditional statement, a `batch()`, or lives in a DO.
- **D1 runs one query at a time per database** (~1,000/s at 1 ms each) and caps at 10 GB. Fine once the polling above is
  fixed; heavy reads can be served from a DO or cached.
- **Pre-1.0 pieces:** D1 read replication is beta; we don't need it.
- **Ours to run:** forward-only migrations, 7-day Worker logs, Time Travel restores overwrite in place (keep exports).
- **Cloudflare outages** take D1 and DOs down together (D1 is built on DOs), but the relay and R2 already go down with
  them, so this adds no new way for Edit to fail.

## Open questions

- [ ] Confirm in the Convex dashboard which plan each team is on, and where the $20 limit actually applies.
- [ ] How Repack, the feedback site and Writer desktop call Convex (their repos aren't on mandalorian).
- [ ] Whether the farm's per-owner DO holds when one owner runs many machines at once (heartbeat rate × machines).
