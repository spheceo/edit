# Moving off Convex: Cloudflare D1 + Durable Objects

The plan for moving Edit's backend off Convex (prod `unique-shrimp-228` in team `alt/mamagi`, dev
`determined-heron-867`) onto Cloudflare D1 and Durable Objects, with no interruption to the team's work. Delete this
file when the move is done. Edit paths are relative to `app/`; Convex paths are in the accounts repo
(`spheceo/accounts`, `convex/`).

## Why

- **Dec 5, 2026:** Convex disabled the deployment for "exceeding the free plan limits". The mamagi team was on the
  free plan; the $20 spending limit and the invoices Sphe pays are on another team. Every function failed:
  `accounts:refresh` answered 500, so no Edit could renew its sign-in, and uploads, voice-overs, downloads, the farm
  and reviews all stopped for about 30 minutes, until the limit was raised.
- **Billing:** Convex charges at irregular times in the month and turns a deployment off at its limit. Cloudflare bills
  monthly in arrears, with at most one mid-cycle "threshold" invoice per account; usage over what's included is billed,
  not cut off (unless we opt into a spending limit, which pauses services, so we leave it off). Budget alerts only email.
- **Cost:** at today's load (~4M calls, ~200K writes a month, under 1 GB), Workers Paid ($5, already on: the relay has
  Durable Objects and Workflows) covers D1 and the Durable Objects almost entirely: about **$5–10 a month**.
- **One provider:** the relay, the accounts site and R2 already run on Cloudflare. Removing Convex removes a failure
  domain instead of adding one, and drops a hop from the relay to Convex in eu-west-1.

## The goals

1. **No interruption.** Nobody stops working for the move, and nobody has to sign in again. The only visible moment is
   a pause of seconds to a minute at the switch, which Edit already rides out as a network blip.
2. **Every Edit moves at once**, whatever nightly it runs. A Mac that hasn't updated must never write somewhere a Mac
   that has can't see.
3. **Every step can go back** until Convex is turned off.
4. **Dev first, always.** Nothing touches prod until it has run on dev (`edit-relay-dev`, `~/.edit-dev`, the trial
   server) and on two Macs.

## What's in Convex today

From the Dec 5 inventory of `convex/`:

- **~38 tables:** 11 for accounts, 3 for the farm, ~24 for the rest. ~180 functions (54 queries, 115 mutations, 2
  actions, 12 internal), ~11,500 lines. No search or vector indexes, no components, no HTTP actions.
- **Callers:**
  - **The accounts Worker** (`src/store.ts`, `ConvexHttpClient`, `accounts:*` only).
  - **The Edit relay**, by function name: `/v1/cloud/convex` (`apps/relay/src/cloud.ts`), `/v1/cloud/writer/convex`
    (`writer_cloud.ts`), `/v1/ideas/convex` (`ideas.ts`), plus `live_channels.ts` and `jobs.ts`. Plain `fetch` to
    Convex's `/api/{query,mutation,action}` with a service token and a `caller` built from the verified JWT. Each route
    checks the function against an allowlist, and `relay-old-clients.test.ts` keeps older builds' calls working. Almost
    every Edit call goes this way.
  - **The Edit server directly**, over Convex's WebSocket: only `farm/convex.ts` (prod URL hard-coded) and
    `remote_support.ts` (URL from the relay's `/v1/cloud/support-config`).
  - **Outside this repo:** Repack's server, the feedback site (`reviewPage`, with `ctx.auth`), the Writer desktop app
    and its writer-relay. Not inventoried yet.
- **Live subscriptions (only three):** `editFarm:mine` (tasks pushed to a machine), `editFarm:task` (a parent export
  watching its chunks), `editSupport:pending` (remote-support commands pushed to a Mac). Everything else is
  request/response, much of it polled: reviews and scripts every 120 s, locks every 30 s, archive every 300 s.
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

## The design

### Who owns what

- **The accounts site owns accounts.** Its own D1 database (`accounts`, `accounts-dev`), bound to the accounts Worker:
  people, requests, permissions, apps, codes, sessions, kicked, devices, machines, audit. Kept apart so a mistake in
  Edit's data can never sign anyone out.
- **The relay owns everything else.** One D1 database per environment (`edit`, `edit-dev`) bound to the relay, plus the
  Durable Objects below. The new backend code lives in `apps/relay/src/db/` (one file per area, replacing the matching
  `convex/*.ts`), so Edit's data and the code that serves it are in this repo.
- **The other apps call the relay**, not a database: the feedback site, Repack and Writer desktop move to relay
  routes for the tables they share (reviews above all).

### D1: the tables

- Convex tables map to SQL tables one to one at first (same names in snake_case, same fields), so the copy and the
  comparison are mechanical. Indexes become SQL indexes. `any` fields become JSON text columns. Reshaping comes later,
  if at all.
- **IDs:** every row keeps its Convex `_id` as its primary key (text), and new rows get IDs of the same shape, so any ID
  a client or URL already holds still works after the switch. References between tables stay as these IDs.
- **Typed access:** Drizzle ORM for the schema and queries (typed rows, generated migrations), applied with
  `wrangler d1 migrations`. Large JSON fields are validated on the way in, as the Convex validators do now.
- **Read-modify-write without interactive transactions:** each becomes one conditional statement or one `batch()`
  (a batch is a transaction). D1 runs one query at a time per database, so a single statement is never interleaved.
  - Locks: `INSERT … ON CONFLICT (key) DO UPDATE SET holder = ?, token = ?, until = ? WHERE locks.until < ? OR
    locks.holder = ?`, then check the changed-row count. Renew and release are `UPDATE … WHERE key = ? AND token = ?`.
  - Revision-checked saves (`commitProject`, `commitScript`, `ideas:commit`, `thumbnails:commit`): `UPDATE … SET
    rev = rev + 1, … WHERE id = ? AND rev = ? AND EXISTS (SELECT 1 FROM locks WHERE key = ? AND token = ? AND
    until > ?)`. Zero changed rows means a conflict or a lost lease, as today.
  - The review counter: a `batch()` of `UPDATE review_seq SET n = n + 1 WHERE app = ?` and an `INSERT` of the note
    taking `(SELECT n FROM review_seq WHERE app = ?)`.
  - `saveLibraryVersion`: a `batch()` inserting version `latest + 1` with a unique `(key, n)` index, so a racing save
    fails instead of overwriting.
- **Project bodies** leave Convex file storage for R2 (`edit/projects/<id>/body/<rev>`), written before the commit
  that points at them; the old body is deleted after the commit, through the existing `cleanup` queue.

### Durable Objects

- **`Farm`, one per owner:** machines, the task queue and placement in its own SQLite, so `claim`, `renew`, `split`,
  `end` and the placement after `heartbeat`/`finish`/`release` stay single-threaded transactions as in Convex. Its
  alarm replaces the `editFarm:sweep` cron. Task logs stay in its SQLite, purged after 30 days.
- **`Support`, one per device:** remote-support commands, pushed to the device, replacing `editSupport:pending`
  (and Writer's support the same way).
- **`Live`, one for the team** (sharded per owner if it ever needs to be): the change feed described next.

### Live updates

Convex works out by itself which clients need an update. Here, each write says what it changed:

- Every Edit server keeps **one WebSocket to the relay**, which hands it to the `Live` object (hibernating, so idle
  sockets cost nothing). The socket carries the person's verified token, renewed like any call.
- The Edit server **subscribes to topics:** `project:<id>`, `script:<id>`, `reviews:<app>`, `library`, `channels`,
  `farm:<owner>`, `support:<device>`.
- After any write commits, the relay posts the topics it touched to `Live`, which sends **"changed: <topic>"** to the
  subscribers. The Edit server then re-reads through the relay as it does now. Only notices are pushed, never data, so
  permissions stay where they are (in the read).
- **Polling stays as the floor**, slowed down (5 min instead of 30–120 s), so a dropped socket or a missed notice
  costs at most one interval, never correctness.
- The farm and support objects push on the same socket: their task and command updates replace the three Convex
  subscriptions.
- What gets better: review notes, a teammate's change to a shared project, new teaching and script changes arrive in
  about a second instead of up to two minutes, and most polling calls disappear.

### Sign-in

Unchanged at the accounts site. The relay already verifies the accounts JWT (`apps/relay/src/auth.ts`) and builds the
`caller` that `convex/access.ts` checks; the same checks move into `apps/relay/src/db/access.ts`. The Durable Objects
are reached only through the relay, which passes them the verified caller. `ctx.auth` and the three `customJwt`
providers go away.

## How we switch without interrupting anyone

The switch happens **in the relay**, not in a nightly: every Edit build reaches Convex through the relay by function
name, so when the relay changes where a function is answered, every Mac moves at the same moment, updated or not.

### The backend switch

- Each relay route answers a function in one of three modes:
  - **`convex`**: forwarded to Convex, as today.
  - **`shadow`**: forwarded to Convex, whose answer is returned; the same call then runs against D1 in
    `ctx.waitUntil`, and for queries the two answers are compared. Mismatches are logged and counted per function,
    never shown to anyone.
  - **`d1`**: answered from D1 and the Durable Objects only.
- The mode is kept in a small `Switch` Durable Object, read by the relay with a few seconds' cache, so a flip needs no
  deploy and takes effect everywhere within seconds. It is one mode for the whole backend in prod (dev may mix per
  area while building), because the tables reference each other.
- The accounts Worker gets the same three modes for `accounts:*`.

### Shadowing prod

- **Writes:** in `shadow`, the D1 side only proves the code runs the same mutation without errors. Its data isn't
  trusted, because a shadow write can fail or race independently.
- **Data:** a **diff job** (a relay cron every few hours) exports Convex (`npx convex export`, or a paginated
  internal query per table), compares it with D1 by `_id`, field by field, and reports differences per table. Before
  a diff, D1 is reloaded from the same export, so the diff tests the code, not drift.
- **Exit test:** a week of prod traffic with zero query mismatches and zero unexplained diffs, on every function
  that's called at least once in that week. Functions nobody called get a recorded call replayed on dev.

### The switch itself

1. Announce nothing: it should be invisible.
2. The `Switch` goes to **`frozen`**: writes answer **503 with `Retry-After: 30`**, which Edit already treats as
   temporary and retries (locks keep their time; reads keep coming from Convex).
3. Export Convex, load D1 from the export (one script, idempotent; the data is small), run the diff once: it must be
   empty.
4. Flip to **`d1`**. Writes resume against D1, and the Edit servers' retries go through.
5. Watch the relay logs and the error counts for an hour.

Rehearsed at least twice on dev with Macs working on dev projects during it, including the way back.

### The way back

- For a week after the switch, the relay **mirrors every D1 write back to Convex** in `ctx.waitUntil` (best effort,
  logged), so Convex stays close to current.
- Flipping back is the switch in reverse: freeze, export D1, `npx convex import --replace` per table, diff, flip to
  `convex`. Rehearsed on dev too.
- After the week, mirroring stops, Convex is exported once more for the archive, and the deployments are turned off.

### The parts that need an update

The farm and remote support talk to Convex directly from the Edit app, so they need a nightly:

1. A nightly where `farm/convex.ts` and `remote_support.ts` use the relay's WebSocket when the relay says the backend
   is `d1`, and Convex otherwise. It ships **before** the switch.
2. The switch happens once every Mac reports that nightly (the relay sees each build's version). A Mac still on an
   older build after the switch keeps working for everything else and simply drops out of the farm and remote support
   until it updates.

## The order of work

Each step lands on dev, then prod, without changing what prod does until the switch.

0. **Stop wasting Convex calls** (a normal nightly, before anything else, so Convex can't shut us off mid-move):
   - [ ] The agent's teaching: `agent_library.ts` `refreshSkills` lists the skills (with each item's `latest`), then
     calls `edit.libraryVersion` once per skill on every turn start, project open, channel page, lane refresh and
     teaching-gate wait, at most every 30 s per Edit: ~1000 calls a minute on Dec 5, 2.6M of 3.8M calls. A saved
     version never changes, so keep each skill's text on the Mac keyed by `(key, n)` and only ask for versions not
     held. The same cache serves `effects.ts`, `teaching_read.ts`, `lanes.ts` and `fetchInto`.
   - [ ] `edit.libraryVersions` (119K): the same cache; only ask for versions past the newest held.
   - [ ] `writer.listScripts` (91K): only scripts changed since the last pull, without `files`/`summary` in the list.
   - [ ] Reviews (`changes`/`open`, 79K each): `open` only when `changes` says something moved.
   - [ ] The farm's `ConvexClient` calls `setAuth` again after each renewed sign-in, so it never stays without a
     token after an outage (Dec 5: "Edit sign-in required" on every farm call until Edit restarted).
1. **Foundations:** D1 databases (`edit`, `edit-dev`, `accounts`, `accounts-dev`); the Drizzle schema for all tables;
   the export → D1 loader; the diff job; the `Switch` object and the three modes on every relay route and in the
   accounts Worker. All modes `convex`.
2. **Port every function** to `apps/relay/src/db/` (and the accounts repo's own `db/`), area by area, each with tests
   in `vitest-pool-workers` that run the same calls against Convex dev and D1 and compare:
   library → channels and groups → Later/Seen, notes, media, project sizes, cleanup → reviews → ideas, thumbnails →
   Writer scripts → projects and locks (bodies to R2) → support → farm → accounts.
3. **Live updates:** the `Live`, `Farm` and `Support` objects, the relay WebSocket, the Edit server's client for it, and
   topics posted after each write. Ships in a nightly that still uses Convex (step 6 of the switch above).
4. **The other apps:** the feedback site, Repack and Writer desktop move to relay routes. Each still reaches Convex
   behind them until the switch.
5. **Shadow on dev, then prod.** Fix until the exit test passes.
6. **Rehearse the switch and the way back on dev**, twice, with Macs working.
7. **Switch prod.** Then a week of mirroring back.
8. **Turn Convex off:** stop mirroring, export for the archive, delete `convex/`, the relay's Convex forwarding, the
   Convex clients and their env vars, and this file.

**Estimate:** about two weeks for steps 1–3 and 5–7 in this repo and the accounts repo, plus step 4 once we have those
repos, plus the shadow week. Step 0 ships first, in days.

## Edit's rules this has to keep

- **Every wait names what ends it** (`census.test.ts`, `remote_actions.ts` `selfCheck`): the WebSocket's reconnect,
  the frozen 503's retry, the diff job.
- **Never block the server's single thread** (`thread.ts`): the new socket client is async like the rest.
- **Dev and prod stay separate:** separate D1 databases and objects per environment, as the relay is split now.
- **Few env vars:** the database and object bindings live in `wrangler.toml`; the switch's mode lives in the `Switch`
  object, not in a variable.
- **`just bad-day`** gets cases for the socket dropping, the relay frozen, and a write landing during the switch.

## Risks

- **No reactive queries.** We write the change feed; a topic left out of a write means a stale view until the next
  poll. Mitigation: each write function declares its topics next to it, and a test checks every mutation declares
  some.
- **D1 runs one query at a time per database** (~1,000/s at 1 ms each) and caps at 10 GB. Fine once step 0 is done;
  heavy reads can be cached in the relay or served from a Durable Object.
- **Shadow writes can disagree** for reasons that aren't bugs (timing, `Date.now()`); the diff job reloads D1 before
  comparing and ignores time fields within a tolerance.
- **The other apps' repos** aren't on mandalorian yet; until they are, step 4 is unknown work.
- **Ours to run:** forward-only migrations, 7-day Worker logs, D1 Time Travel restores overwrite in place (so the
  archive export matters).
- **Cloudflare outages** take D1 and Durable Objects down together (D1 is built on them), but the relay and R2 already
  go down with them, so this adds no new way for Edit to fail.

## Open questions

- [ ] Which Convex `_id`s reach clients and URLs (farm task ids, review note ids, media ids): kept as primary keys
  either way, but each should be known.
- [ ] How the feedback site, Repack, Writer desktop and writer-relay call Convex; their repos are needed here.
- [ ] Whether one `Farm` object per owner holds when an owner runs many machines (heartbeats × machines per second).
- [ ] Whether `projectBusy` and the placement's reads (up to 300 rows) fit a Durable Object's CPU per request.
- [ ] Confirm in the Convex dashboard which plan each team is on, and where the $20 limit actually applies.
