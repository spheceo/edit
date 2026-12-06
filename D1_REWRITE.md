# Moving off Convex: Cloudflare D1 + Durable Objects

The plan for moving Edit's backend off Convex (prod `unique-shrimp-228` in team `alt/mamagi`, dev
`determined-heron-867`) onto Cloudflare D1 and Durable Objects, with no interruption to the team's work. Delete this
file when the move is done. Edit paths are relative to `app/`; Convex paths are in the accounts repo
(`spheceo/accounts`, `convex/`); the feedback site is `spheceo/feedback`.

Reviewed by GPT 6.2 Astra on Dec 5 against the code in edit, accounts and feedback; its findings are folded in below
(the review's "production blockers" are the sections marked **Must**).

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
- **One provider:** the relay, the accounts site, the feedback site and R2 already run on Cloudflare. Removing Convex
  removes a failure domain instead of adding one.

## The goals

1. **No lost work, no sign-in again.** The only visible moment is the switch itself: a minute or two in which saves
   wait and a few one-shot actions (adding a note, publishing a review) say "try again in a minute". It's done at a
   quiet hour.
2. **Every writer moves at once**, whatever build it runs: every Edit, the CLI, the relay's own jobs, Convex's crons,
   the feedback site's pages. Nothing can write to Convex after the switch.
3. **Every step can go back**, and the way back is proven with data created after the switch before we rely on it.
4. **Dev first, then a rehearsal environment, then prod.**

## What's in Convex today

- **~38 tables:** 11 for accounts, 3 for the farm, ~24 for the rest. ~180 functions (54 queries, 115 mutations, 2
  actions, 12 internal), ~11,500 lines. No search or vector indexes, no components, no HTTP actions.
- **Every writer** (Astra: the switch has to fence all of these, not just the relay routes):
  - The accounts Worker (`src/store.ts`, `ConvexHttpClient`, `accounts:*`), and accounts' laptop scripts that call
    Convex directly with `ACCOUNTS_READ_TOKEN` or the service token (`audit`, `report-access`, `seed`,
    `refresh-apps`): they need a D1 path before the switch (the D1 ports take no token).
  - The Edit relay, by function name: `/v1/cloud/convex` (`apps/relay/src/cloud.ts`), `/v1/cloud/writer/convex`
    (`writer_cloud.ts`), `/v1/ideas/convex` (`ideas.ts`), `live_channels.ts`; its Drive workflow registers media
    directly (`jobs.ts:209`); its crons call `cleanup:due`/`settle` and `footage:sweep`; its cleanup consumer deletes
    R2 objects before settling the row (`cloud.ts:752`).
  - The Edit server directly over Convex's WebSocket: `farm/convex.ts` (prod URL hard-coded, `:54`) and
    `remote_support.ts` (only accepts a `.convex.cloud` endpoint, `:158`).
  - The operator CLI `scripts/remote.ts` (`:104`), its own connection.
  - Convex's own crons: `edit:sweepUploads` (daily) and `editFarm:sweep` (every minute) (`convex/crons.ts:5`).
  - The feedback site: its Worker, and its **browser pages subscribe directly** to `reviewPage:page` and
    `reviewPage:version` (`feedback/src/client/app.tsx:105`, `:193`). So reviewers have live updates today.
  - Repack's server, the Writer desktop app and its writer-relay: **not on this machine; not inventoried.**
- **Live subscriptions:** `editFarm:mine`, `editFarm:task`, `editSupport:pending` (Edit) and `reviewPage:page`,
  `reviewPage:version` (feedback browsers). Everything else is request/response, much of it polled.
- **Convex-specific features:** `ctx.storage` for project bodies; `paginate`; `ctx.scheduler.runAfter(0)`; a
  `"use node"` action (`footageSweep.ts`); crons; `ctx.auth` with `customJwt` (edit, writer, feedback).
- **Data:** small. 6,680 documents on Oct 30 plus newer tables; large fields up to 512 KB; footage is on R2.
- **Precedent:** the Oct 30 move from Repack's deployment to mamagi (`accounts/docs/mamagi.md`,
  `scripts/mamagi-copy.ts`) — it preserved table numbers, `_creationTime`, file metadata and raw number types (a JSON
  round-trip broke an import), and took a minute to drain plus 2–4 minutes to copy. Reuse its lessons.

## The design

### One store per environment, with transaction boundaries where Convex had them

Astra found operations that commit across what the first draft split apart: a farm claim checks `projectBusy` across
**all owners** while writing the task and the machine (`editFarm.ts:319`); a machine changing owner requeues its old
owner's work (`:297`); short IDs are unique across the farm (`:580`); a machine kick updates the farm, ends account
sessions, disables support and fails commands (`:840`); creating a channel grants its creator access in the same
transaction (`channels.ts:412`), and token issuance reads live channel rows (`accounts.ts:295`). So:

- **One D1 database per environment** (`edit`, `edit-dev`) for everything, accounts included, bound to both the relay
  and the accounts Worker (same Cloudflare account; to confirm). Accounts tables stay in it so grants, channels and
  sessions stay in one transaction.
- **One `Machines` Durable Object per environment** for the farm and remote support together: machines, tasks, task
  logs, support devices and commands in its own SQLite, so claim (with the cross-owner `projectBusy` check), split,
  cascade, owner transfer, lease expiry and command claim/finish are single-threaded transactions as in Convex. It
  reuses `editFarmPlace.ts`'s placement function. Its alarm replaces `editFarm:sweep`, armed after import and re-armed
  while work remains. Split per owner only if a benchmark says one object can't keep up.
- **A machine kick** writes one authoritative **denial record** (in D1, read by `Machines`, the accounts Worker and the
  relay), then completes its effects durably (sessions ended, support disabled, commands failed), retried until done.
- Review machine check-ins (`reviews.ts:1229`, which write account data) and channel grants get an explicit owner in
  the schema.

### D1: tables, IDs and access

- Convex tables map to SQL tables one to one at first (same fields, JSON text for `any`), so the copy and comparison
  are mechanical. Drizzle ORM for typed schema and queries; `wrangler d1 migrations` to apply them.
- **IDs: every public identifier is preserved on its own terms**, not by "IDs of the same shape":
  - a person's ID is the JWT `sub` (`tokens.ts:69`), kept as is;
  - review note IDs are Convex `_id`s exposed to clients and feedback URLs (`feedback/src/worker/index.ts:332`): kept
    as the row key, and new ones generated in a format that can't collide with Convex's;
  - shared review links use their own random token (`reviewStore.ts:42`); farm task IDs and short IDs
    (`editFarmSchema.ts:79`) and media sources (`edit.ts:363`) are application IDs; review R2 keys use project or
    script IDs (`server/src/reviews.ts:1158`): each kept;
  - other `_id`s that never leave the backend are kept as row keys for the copy and the diff only.
  A test lists every identifier a client can hold and checks each survives the copy and works after it.
- **Access:** `convex/access.ts`'s checks move to `apps/relay/src/db/access.ts`, run against the caller the relay
  already verifies (`apps/relay/src/auth.ts`). `ctx.auth` and the `customJwt` providers go away.

### Each write's real contract, not one generic pattern

Every mutation is ported with its exact semantics, create and update specified separately, keyed by its public ID,
with the same return values and typed outcomes (`locked`, `conflict`, `missing_body`, …). A zero-row conditional
update is a successful statement, so anything after it in a `batch()` is guarded on it too. The ones Astra checked:

- **`acquireLock`** (`edit.ts:297`): force and same-holder reacquisition; a fresh token each time; `until == now`
  counts as expired; `openedAt` updated even when refused.
- **`renewLock`**: accepts an expired lease with the matching token until a successor takes it. **`releaseLock`**:
  deletes only the matching token.
- **`commitProject`** (`edit.ts:204`): an existing project needs a live matching token; a first project at base zero
  can be created without one when nobody holds a live lock.
- **`writer:commitScript`** sends **no lock token** (`writer/cloud.ts:1644`): `writer-<id>` locks are advisory; the
  save is by base revision only. **`ideas:commit`**, **`thumbnails:commit`**: by base revision only.
- **The review counter and parent counts** (`reviewStore.ts:160`, `:324`): sequence initialisation, `openCount`,
  `noteCount`, approval with `retireOthers`.
- **`saveLibraryVersion`** (`edit.ts:1056`): optional `latest` precondition, duplicate `source`, separate `current` and
  `latest` pointers (a proposal moves `latest`, not `current`).

### Project bodies

The installed upload protocol stays: `edit:uploadUrl` with `{}`, POST the bytes, get JSON with `storageId`, commit
with that ID and `baseRev` (`cloud_projects.ts:1108`).

- The relay gets a **compatible POST upload endpoint** that stores each upload as an **immutable object under an opaque
  ID** (`edit/projects/<id>/uploads/<opaque>`), never under the revision: two saves racing from one revision can't
  overwrite each other's bytes.
- The commit attaches the object to the winning revision atomically, after checking ownership, stored size, lease and
  base revision. Unreferenced objects are deleted after a grace period.
- **Reads of `edit/projects/` go only through the project's authorised download path**: the generic R2 read route
  doesn't check that prefix today (`relay/src/cloud.ts:224`, `authz.ts:216`); that's fixed before any body moves.
- Existing `_storage` bytes are copied and hash-checked, like `mamagi-copy.ts:130`. An upload URL or `storageId`
  issued by Convex before the switch and committed after it is accepted for a short window by mapping it to its
  copied object.
- Acceptance: two competing uploads, then the winning revision downloaded by an old build.

### Live updates

Kept narrow for the move; broadened afterwards.

- **During the move, nothing that polls today changes.** No team-wide feed yet.
- **What has to push** (the five subscriptions above) moves to WebSockets on Durable Objects:
  - Edit's farm and support: one socket from each Edit server to `Machines` through the relay.
  - Feedback pages: a socket to a small `Review` object per review.
- Every subscription **reads authoritative state immediately on subscribe, reconnect, wake and token change**, then
  takes pushes. Fallback reads are bounded by the real deadline: a support command can expire in a minute
  (`editSupport.ts:267`), the farm renews every 30 s (`farm/worker.ts:23`), a parent export waits on its children
  (`farm/run.ts:313`). Topics are authorised on subscribe and on token renewal, and sockets close on revocation
  (`relay/src/auth.ts:208`).
- Tests: a committed write whose notice is lost; a connection that stays open through the loss.
- **After the move:** the team-wide "changed: <topic>" feed for projects, reviews, scripts and teaching, so those
  arrive in a second and polling slows down.

## How we switch

### Before the switch: everything through one boundary

1. **A preparatory nightly** in which Edit's farm, remote support and the CLI make **all** their calls through the
   relay (HTTP plus the relay's WebSocket), while Convex is still the store behind it. The relay forwards to Convex and
   pushes updates (a Durable Object holding the Convex subscription, or polling Convex every couple of seconds).
2. The relay's Drive workflow, cleanup consumer and crons call one backend module, not Convex directly.
3. The feedback site's pages and Worker go through relay routes (or the same backend module) for reviews.
4. Repack, Writer desktop and writer-relay are inventoried and moved the same way. **Until they are, there is no
   switch.**

After this, every writer reaches Convex through code we can switch, and every Edit build that matters is one that does.

### Proving the new backend

Astra: reloading D1 from an export and diffing it tests the loader, not the code, and comparing live calls at
different moments gives false mismatches (fresh lock tokens, review link tokens, later calls using the primary's
values). So proof comes in three separate parts:

- **The loader:** one consistent Convex snapshot (with `_storage` bytes), loaded into D1 and R2, diffed field by field
  and hash by hash. Must be empty.
- **Behaviour:** two isolated stores seeded once from the same snapshot (a disposable Convex deployment and a D1
  database), the same **ordered** scenarios replayed against both with a **controlled clock and generated values**,
  then responses, typed errors, final rows and intended external effects (R2 writes and deletes, revocations)
  compared **before** any reload. Scenarios include conflicts, retries, denials, deletes, a lost commit response, two
  Macs on one project, the farm's split/claim/cascade, and recorded real call sequences from prod (requests only,
  replayed in the isolated stores).
- **Prod reads only:** in prod, the relay may run **side-effect-free queries** against a D1 copy as of a known
  snapshot and compare. **Never shadowed in prod:** any mutation, cleanup, storage operations, farm and support
  dispatch, and every accounts lifecycle call. `accounts:refresh` is tested only in a disposable store with the same
  hashes (the Worker derives the next secret deterministically, `src/app.ts:292`) on both sides of the 60-second grace,
  with revocations sent to an isolated sink: replaying the real handler could delete a session and publish an app-wide
  cutoff for that person (`src/revoked.ts:86`).

**A rehearsal environment of its own**: today a dev farm claim is refused (`editFarm.ts:326`) and dev's channel
changes go to prod (`relay/src/live_channels.ts`), so dev can't rehearse a switch. The rehearsal gets its own relay,
accounts Worker, Convex deployment, D1, `Machines` and farm, loaded from a prod snapshot, with channel forwarding off
(accounts' `wrangler.jsonc` needs a rehearsal environment bound to that D1 and that relay's `Backend`).

### The switch

1. **Pre-copy** the bulk data and all `_storage` bytes the day before; at the switch, copy only what changed.
2. **Fence at the source:** a Convex deploy adds a `frozen` flag that every Convex mutation checks first and refuses
   with the existing migration answer (which `cloud_projects.ts:441` already recognises and backs off on). Then stop
   Convex's crons and the relay's cleanup consumer, **drain** calls already admitted, and record the last write
   included. Reads keep coming from Convex meanwhile.
3. **Per-operation behaviour during the freeze** (Astra: a blanket 503 assumption is wrong):
   - queries: answered by Convex as usual;
   - project and script saves: refused with the migration answer, which the sync loop backs off on (up to 60 s) and
     retries; dirty work stays on the Mac;
   - lock renewals: refused; **leases are preserved with their tokens**, and every lease live at the fence gets its
     time extended at the thaw by the freeze's length plus a margin, so nobody's project is taken because of the
     switch (`writer-<id>` leases too);
   - the farm: drained before the fence (no new placements for a few minutes), or its leases preserved and extended
     the same way;
   - one-shot actions (`edit:addNote` throws before recording success, `edit_notes.ts:119`; publishing a review):
     say "Edit's cloud is updating, try again in a minute". Accepted as the visible part; done at a quiet hour.
4. Copy the delta, diff (must be empty), flip the relay and the accounts Worker to D1, and thaw with the lease
   extension.
5. **Convex stays frozen for good.** An old Mac waking after the switch, the old CLI, anything that still reaches
   Convex directly gets a harmless refusal, never a write nobody sees. Rehearsed explicitly.
6. A two-Mac rehearsal, timed, with a late lock renewal, an interactive note and a lost commit response, twice in the
   rehearsal environment before prod.

### The way back

Astra: a best-effort mirror back to Convex can't reproduce generated IDs, lock tokens, session rotations or storage
attachments, and `waitUntil` work can be cancelled. So:

- Every committed D1 write also appends to an **ordered change log** in the same `batch()` (deletes included), and
  `Machines` and R2 body attachments log the same way. Body bytes are kept until the way back is retired.
- A tested **reverse loader** turns the change log (or a full coordinated export of D1, `Machines` and the body
  objects) into a Convex import, preserving IDs, `_creationTime` and number types like `mamagi-copy.ts`.
- **Proof:** restore into a disposable Convex deployment and use, through an installed build, the **same** post-switch
  session token, review link, note ID and project revision.
- Until that proof passes, the only way back is to before the first D1 write. After it passes, Convex stays frozen
  but restorable for two weeks, then is exported for the archive and turned off.

## The order of work

0. **Stop wasting Convex calls** (a normal nightly, compatible with every installed build):
   - [x] **The agent's teaching cache.** `agent_library.ts` `refreshSkills` calls `edit.libraryVersion` once per skill
     on every turn start, project open, channel page, lane refresh and teaching-gate wait, at most every 30 s per Edit
     (~1000 calls a minute on Dec 5; 2.6M of 3.8M). `libraryVersion` serves the item's **`current`** version
     (`edit.ts:1008`), and a saved version never changes. Cache each item's text keyed by environment, key and
     `current`, scoped to the list the person is currently allowed to read; drop it when the key is reused or the
     library is reset (`edit.ts:1191`). Only ask when `current` isn't held. The same cache for `effects.ts`,
     `teaching_read.ts`, `lanes.ts` and `fetchInto`, and `libraryVersions` asks only past the newest held.
   - [x] **Writer's list:** keep the full `writer:listScripts` answer for older builds (they rebuild their set from it
     and read `files` and `summary`); add a separate changes-since call with tombstones and a full resync for new
     builds.
   - [x] **Reviews:** keep `reviews:open` polling until there's a review-level change cursor (approval and deletion
     don't move the note sequence, `reviews.ts:2318`).
   - [x] **The farm** calls `setAuth` again after each renewed sign-in (Dec 5: "Edit sign-in required" until restart).
   - [x] `relay-old-clients.test.ts` gets real response and failure fixtures from old builds, not just route names.
   - [ ] Deploy accounts' Convex to prod (`writer:scriptChanges` with its `changedAt` stamps, `edit:libraryVersionsSince`;
     on dev since Dec 6): until then new builds fall back to the whole lists. Recording the fixtures found Convex
     quotes a refused argument back with the relay's token; the relay now writes it out, so consider rotating
     `CONVEX_SERVICE_TOKEN` once that nightly's relay is live.
1. **Inventory and boundary:** Repack, Writer desktop and writer-relay inventoried; the preparatory nightly (farm,
   support, CLI through the relay); the relay's jobs, crons and cleanup through one backend module; the feedback site
   through the relay.
2. **Foundations:** the D1 schema, the snapshot loader and its diff, the scenario runner with a controlled clock, the
   rehearsal environment, the body upload endpoint with its authorisation fix.
3. **Port every function** with its real contract, area by area, each passing the scenarios against Convex and D1:
   library → channels and groups → Later/Seen, notes, media, sizes, cleanup → reviews → ideas, thumbnails → Writer →
   projects, locks and bodies → `Machines` (farm and support) → accounts.
4. **The pushes:** `Machines` and `Review` sockets, authorised, with the reconnect reads and deadline-bound fallbacks.
5. **Prod read-only comparison** for a week; the change log and the reverse loader; the way-back proof.
6. **Rehearse the switch and the way back** twice, two Macs, timed.
7. **Switch prod** at a quiet hour.
8. **Two weeks later:** archive Convex, turn it off, delete `convex/`, the Convex forwarding and clients, their env
   vars, and this file. Then the team-wide live feed.

**Estimate:** step 0 in days. Steps 1–7 about 4–6 weeks of careful work, longer if Repack or Writer desktop hold
surprises. The first draft's 2–3 weeks left out the fencing, the real contracts, the rehearsal environment and the
proven way back.

## Edit's rules this has to keep

- **Every wait names what ends it** (`census.test.ts`, `remote_actions.ts` `selfCheck`): the sockets' reconnects, the
  freeze's backoff, the alarms.
- **Never block the server's single thread** (`thread.ts`).
- **Dev and prod stay separate:** separate D1 databases, objects and rehearsal environment.
- **Few env vars:** bindings in `wrangler.toml`; the switch's state in a Durable Object, not a variable.
- **`just bad-day`** gets cases for a socket dropping, the freeze, a write during the switch and an old Mac waking
  after it.

## Open questions

- [ ] How Repack, Writer desktop and writer-relay call Convex (not on mandalorian).
- [x] Whether the relay and the accounts Worker are in the same Cloudflare account (to share one D1 database): they are
  (`35d80c36…`); accounts' `wrangler.jsonc` binds D1 `edit` and edit-relay's `Backend`.
- [ ] How the preparatory nightly's relay pushes farm and support updates while Convex is still the store.
- [x] Whether one `Machines` object keeps up with every machine's heartbeats and a 1000-chunk split (benchmark).
  It does (`bun scripts/d1/bench-machines.ts`, the object in local workerd): a heartbeat ~0.7 ms, 60 machines' at
  once ~35–55 ms a round of the 15 s between them, ~8 ms each with 1000 chunks waiting; the split in one transaction
  ~220 ms, a chunk claim ~1.5 ms, a chunk finish ~75 ms while ~800 wait (it places the owner's queue again, as
  Convex does), cancelling the rest ~190–250 ms. With every Edit's socket open (each machine's work and support
  commands, and the export's chunks) a round of 60 heartbeats is ~40–70 ms, once the object reads a watch again only
  when a commit wrote within what it read and a burst's commits once (reading every watch after every write made it
  ~2 s); a chunk's claim and finish then take ~120 ms together at the caller, the export's ~300 KB answer pushed after
  each, so 60 machines' ~3 chunks a second use under half the object. Watch the finish and that answer if exports
  grow past 1000 chunks.
- [ ] Confirm in the Convex dashboard which plan each team is on, and where the $20 limit applies.
