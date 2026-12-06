import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";

import type { D1 } from "../../apps/relay/src/db/d1";
import { STATE_MS } from "../../apps/relay/src/db/backend";
import type { R2Like } from "../../apps/relay/src/db/local";
import { deltaCopy, type Delta } from "./delta";
import { diff, load } from "./load";
import { ACCOUNTS_SITES, bucketOf, RELAYS, remoteD1, remoteR2, remoteTarget, SOURCES, type RemoteEnvironment } from "./remote";
import { compare, fromLog, fromTables, writeImport } from "./reverse";
import { convexImport, convexRun, exportOf, readSnapshot } from "./snapshot";

/**
 * The switch from Convex to D1, and the way back (D1_REWRITE.md, "How we
 * switch" and "The way back"), as one script for the rehearsal and for prod:
 * the same steps, the same checks, only `--env` differs.
 *
 *   bun scripts/d1/switch.ts reach    --env prod        read only: wrangler's sign-in reaches its D1 and bucket (before the day)
 *   bun scripts/d1/switch.ts sign-in  --env prod        an admin's sign-in for the run (the device code, approved once)
 *   bun scripts/d1/switch.ts precopy  --env prod        the day before: Convex's snapshot into the empty D1, Machines and R2
 *   bun scripts/d1/switch.ts switch   --env prod        fence, drain, delta, diff, leases, flip, thaw (a minute or two)
 *   bun scripts/d1/switch.ts call-off --env prod        frozen from convex → convex again, Convex thawed (before the flip only)
 *   bun scripts/d1/switch.ts back     --env prod [--into dev]   D1's change log into Convex, and the relay on Convex again
 *   bun scripts/d1/switch.ts empty    --env rehearsal   a rehearsal's D1 and Machines emptied (never prod's)
 *
 * The switch, step by step, each checked before the next and called off
 * (the relay to convex, Convex thawed) if any fails before the flip:
 * 1. Checks: the relay on convex with every function ported, Convex open, D1
 *    pre-copied, the admin's token fresh enough to outlast the freeze (the
 *    accounts site can't renew it while frozen), wrangler signed in.
 * 2. Fence: the relay frozen (every write told "moving", which every Edit
 *    backs off on, keeping its work; reads still from Convex), settled on
 *    every isolate; then Convex's own fence (accounts' convex/fence.ts), so
 *    crons, old Macs and anything calling Convex directly are refused too.
 * 3. Drain and the last write: Convex runs mutations one at a time, so its
 *    fence's commit is the cut: every write before it is in the next export,
 *    any after is refused. Its time is recorded as the last write's.
 * 4. Delta: Convex exported again (it must carry the fence: the export is
 *    after the cut), copied over the pre-copy by what differs (delta.ts).
 * 5. Diff: every row field by field, every table number, the new files by
 *    SHA-256 (the rest present at their size). Must be empty.
 * 6. Leases: every project lock (`writer-<id>` ones too) and farm task lease
 *    live at the fence gets the freeze's length plus a margin, so nobody's
 *    project is taken because of the switch.
 * 7. Flip: frozen → d1 (the relay, and the accounts Worker, which reads the
 *    same state), settled on every isolate: the thaw. Convex stays frozen.
 *
 * The way back: the relay frozen from d1 (reads from D1, writes wait), D1's
 * change log replayed into a Convex import (reverse.ts) and checked against
 * D1's tables, imported with every id, creation time and file, checked again
 * against a fresh export, and the relay on convex. The import empties Convex's
 * fence, so it's open again.
 *
 * Credentials: the admin's refresh token in `~/.edit-switch/<env>.refresh`
 * (0600; `sign-in` writes it, every renewal rotates it), Convex's deploy key
 * from Infisical (`/mamagi`, checked to be that deployment's), and wrangler's
 * own sign-in for D1 and R2 (remote.ts). Nothing secret is printed.
 */

const DIR = join(homedir(), ".edit-switch");
/** The admin's token must have this long left at the fence: the accounts site can't renew it while frozen. */
const TOKEN_LEFT_MS = 8 * 60_000;
/** Each lease live at the fence gets the freeze's length and this. */
export const LEASE_MARGIN_MS = 2 * 60_000;
/** After Convex's fence, calls the relay admitted before its freeze settled have this long to land or be refused. */
const DRAIN_MS = 2_000;

const say = (line: string) => console.log(`${new Date().toISOString().slice(11, 23)} ${line}`);
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));

// ── The admin's sign-in ──────────────────────────────────────────────────────

type Access = { token: string; expires: number; admin: boolean; sub: string };

const claimsOf = (token: string) => JSON.parse(Buffer.from(token.split(".")[1] ?? "", "base64url").toString("utf8")) as { exp?: number; admin?: boolean; sub?: string };

/** An admin's Edit sign-in for the run: its refresh token in a file, its access token renewed when it runs low. */
export class Operator {
  private access: Access | null = null;
  constructor(
    readonly env: RemoteEnvironment,
    readonly file = join(DIR, `${env}.refresh`),
  ) {}

  static keep(file: string, refresh: string): void {
    mkdirSync(DIR, { recursive: true, mode: 0o700 });
    writeFileSync(file, `${refresh}\n`, { mode: 0o600 });
    chmodSync(file, 0o600);
  }

  /** The access token, with at least `left` ms to run (renewed, the refresh token rotated and kept, when it hasn't). */
  async token(left = 60_000): Promise<string> {
    if (this.access !== null && this.access.expires - Date.now() >= left) return this.access.token;
    if (!existsSync(this.file)) throw new Error(`No admin sign-in for ${this.env}: run \`bun scripts/d1/switch.ts sign-in --env ${this.env}\` first.`);
    const refresh = readFileSync(this.file, "utf8").trim();
    const response = await fetch(`${ACCOUNTS_SITES[this.env]}/app/token`, {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded", "user-agent": "edit switch.ts" },
      body: new URLSearchParams({ client_id: "edit", grant_type: "refresh_token", refresh_token: refresh }),
      signal: AbortSignal.timeout(30_000),
    });
    const body = (await response.json().catch(() => ({}))) as { access_token?: string; refresh_token?: string; error?: string };
    if (!response.ok || body.access_token === undefined || body.refresh_token === undefined) throw new Error(`The accounts site didn't renew the admin's sign-in (${response.status} ${body.error ?? ""}).`);
    Operator.keep(this.file, body.refresh_token);
    const claims = claimsOf(body.access_token);
    this.access = { token: body.access_token, expires: (claims.exp ?? 0) * 1000, admin: claims.admin === true, sub: claims.sub ?? "" };
    if (!this.access.admin) throw new Error("The switch's sign-in isn't an admin's.");
    if (this.access.expires - Date.now() < left) throw new Error(`The admin's token runs for less than ${Math.round(left / 1000)} s even fresh.`);
    return this.access.token;
  }

  /**
   * The device grant (RFC 8628), approved by an admin at the accounts site's /device page; a rehearsal's own approval
   * (`approve`, given the user code) stands in for that page, whose Google sign-in a script can't do.
   */
  async signIn(approve?: (userCode: string) => Promise<void>): Promise<void> {
    const site = ACCOUNTS_SITES[this.env];
    const post = async (fields: Record<string, string>, path: string) => {
      const response = await fetch(`${site}${path}`, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded", "user-agent": "edit switch.ts" }, body: new URLSearchParams({ client_id: "edit", ...fields }) });
      return { status: response.status, body: (await response.json()) as Record<string, unknown> };
    };
    const started = await post({}, "/app/device");
    if (started.status !== 200) throw new Error(`/app/device answered ${started.status} ${String(started.body.error ?? "")}.`);
    const { device_code, user_code, verification_uri } = started.body as Record<string, string>;
    let interval = Number(started.body.interval ?? 5);
    if (approve === undefined) console.log(`An admin opens ${verification_uri} and types ${user_code}.`);
    else await approve(user_code);
    const until = Date.now() + Number(started.body.expires_in ?? 600) * 1000;
    while (Date.now() < until) {
      await sleep(interval * 1000);
      const poll = await post({ grant_type: "urn:ietf:params:oauth:grant-type:device_code", device_code }, "/app/token");
      if (poll.status === 200 && typeof poll.body.refresh_token === "string") {
        Operator.keep(this.file, poll.body.refresh_token);
        this.access = null;
        await this.token();
        say(`Signed in for the switch (kept in ${this.file}).`);
        return;
      }
      if (poll.body.error === "slow_down") interval += 5;
      else if (poll.body.error !== "authorization_pending") throw new Error(`The sign-in ended: ${String(poll.body.error)}.`);
    }
    throw new Error("Nobody approved the code in time.");
  }
}

// ── The relay's backend state ────────────────────────────────────────────────

export type Backend = { state: "convex" | "frozen" | "d1"; since: number | null; settledAt: number | null; missing: string[]; history: { from: string; to: string; at: number }[] };

export async function backendOf(env: RemoteEnvironment, operator: Operator): Promise<Backend> {
  const response = await fetch(`${RELAYS[env]}/v1/admin/backend`, { headers: { authorization: `Bearer ${await operator.token()}` }, signal: AbortSignal.timeout(30_000) });
  if (!response.ok) throw new Error(`The relay's backend state didn't answer (${response.status}).`);
  return (await response.json()) as Backend;
}

/** Flips the relay's backend state and waits until every isolate has read it (`settledAt`). */
export async function flip(env: RemoteEnvironment, operator: Operator, from: Backend["state"], to: Backend["state"]): Promise<Backend> {
  const response = await fetch(`${RELAYS[env]}/v1/admin/backend`, {
    method: "POST",
    headers: { authorization: `Bearer ${await operator.token()}`, "content-type": "application/json" },
    body: JSON.stringify({ from, to }),
    signal: AbortSignal.timeout(30_000),
  });
  const body = (await response.json()) as Backend & { error?: string };
  if (!response.ok || body.state !== to) throw new Error(`The relay didn't flip ${from} → ${to} (${response.status}): ${body.error ?? body.state}`);
  // Each isolate reads the state at most every STATE_MS: waited out on this clock, from the flip's own time.
  const wait = (body.settledAt ?? Date.now() + STATE_MS) - Date.now() + 500;
  if (wait > 0) await sleep(Math.min(wait, STATE_MS + 5_000));
  return body;
}

// ── Steps ────────────────────────────────────────────────────────────────────

type Target = { db: D1; machines: D1; r2: R2Like; dispose(): Promise<void> };

const work = () => mkdtempSync(join(tmpdir(), "edit-switch-"));
const fence = (env: RemoteEnvironment) => convexRun(SOURCES[env], "fence:state") as { frozen: boolean; at?: number; by?: string };
const count = async (db: D1, table: string) => (await db.prepare(`SELECT count(*) AS n FROM "${table}"`).first<{ n: number }>())?.n ?? 0;

/** The day before: Convex's snapshot into the empty D1, the Machines object and R2, diffed (must be empty). */
export async function precopy(env: RemoteEnvironment, operator: Operator): Promise<Record<string, number>> {
  const state = await backendOf(env, operator);
  if (state.state !== "convex") throw new Error(`The relay is ${state.state}: the pre-copy goes in before the switch.`);
  if (fence(env).frozen) throw new Error("Convex is frozen: the pre-copy is taken while it's open.");
  await reach(env);
  const target = await remoteTarget(env, () => operator.token());
  const dir = work();
  try {
    const started = Date.now();
    const snapshot = exportOf(SOURCES[env], dir);
    const counts = await load(snapshot, target);
    const differences = await diff(snapshot, target);
    if (differences.length > 0) throw new Error(`The pre-copy's diff isn't empty (${differences.length}):\n  ${differences.slice(0, 40).join("\n  ")}`);
    say(`Pre-copied in ${((Date.now() - started) / 1000).toFixed(1)} s, diff empty: ${Object.entries(counts).filter(([, n]) => n > 0).map(([name, n]) => `${name} ${n}`).join(", ")}.`);
    return counts;
  } finally {
    await target.dispose();
    rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * Whether this machine's wrangler sign-in reaches the environment's D1 and bucket, read only: a count of D1's tables
 * (migrated or not) and a page of keys listed under the bodies' prefix (prod's bucket name read from Infisical prod). Run before the
 * day (`switch.ts reach --env prod`) and by every pre-copy and switch.
 */
export async function reach(env: RemoteEnvironment): Promise<{ tables: number; bucket: string; listed: number }> {
  const db = remoteD1(env);
  // Its tables, not its rows: prod's D1 is empty until its migrations are applied (`wrangler d1 migrations apply`).
  const tables = (await db.prepare("SELECT count(*) AS n FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_%' ESCAPE '\\' AND name NOT LIKE 'sqlite%'").first<{ n: number }>())?.n ?? 0;
  const bucket = bucketOf(env);
  const listed = (await remoteR2(env).list({ prefix: "edit/projects/uploads/" })).objects.length;
  say(`Reached ${env}'s D1 (${tables} tables) and bucket ${bucket} (${listed} bodies listed${listed === 1000 ? " or more" : ""}).`);
  return { tables, bucket, listed };
}

export type SwitchRun = {
  env: RemoteEnvironment;
  fencedAt: number;
  convexFencedAt: number;
  thawedAt: number;
  delta: Delta;
  leases: { locks: number; tasks: number; byMs: number };
  seconds: { fenceToThaw: number; export: number; delta: number; diff: number };
};

/** Pre-flight: every check the switch makes before it fences anything. Throws what's wrong. */
async function preflight(env: RemoteEnvironment, operator: Operator, target: Target): Promise<void> {
  const state = await backendOf(env, operator);
  if (state.state !== "convex") throw new Error(`The relay is ${state.state}, not convex.`);
  if (state.missing.length > 0) throw new Error(`Functions without a D1 port: ${state.missing.join(", ")}.`);
  if (fence(env).frozen) throw new Error("Convex is already frozen.");
  if ((await count(target.db, "_tables")) === 0 || (await count(target.db, "editProjects")) === 0) throw new Error("D1 hasn't been pre-copied (switch.ts precopy).");
  await reach(env);
  const health = (await (await fetch(`${RELAYS[env]}/health`, { signal: AbortSignal.timeout(15_000) })).json()) as { cloud?: boolean };
  if (health.cloud !== true) throw new Error("The relay's cloud isn't configured (R2 and Convex).");
  const jwks = await fetch(`${ACCOUNTS_SITES[env]}/.well-known/jwks.json`, { signal: AbortSignal.timeout(15_000) });
  if (!jwks.ok) throw new Error(`The accounts site's JWKS answered ${jwks.status}.`);
  await operator.token(TOKEN_LEFT_MS);
}

/** Calls the switch off from the freeze: the relay to convex, then Convex thawed. Safe to run twice. */
export async function callOff(env: RemoteEnvironment, operator: Operator, why: string): Promise<void> {
  say(`Calling the switch off: ${why}`);
  const state = await backendOf(env, operator);
  if (state.state === "frozen" && state.history.at(-1)?.from === "convex") await flip(env, operator, "frozen", "convex");
  else if (state.state !== "convex") throw new Error(`The relay is ${state.state}: calling off goes only from a freeze on the way in.`);
  convexRun(SOURCES[env], "fence:thaw", { by: "switch call-off" });
  say("Called off: the relay is on convex and Convex is open.");
}

/** The switch (see the header): returns its record; any failure before the flip calls it off and throws. */
export async function runSwitch(env: RemoteEnvironment, operator: Operator, hooks: { frozen?: () => Promise<void> } = {}): Promise<SwitchRun> {
  const target = await remoteTarget(env, () => operator.token());
  const dir = work();
  let flipped = false;
  let fenced = false;
  try {
    await preflight(env, operator, target);
    say("Checks passed: the relay on convex, every function ported, Convex open, D1 pre-copied, the admin's token good for 8 minutes.");

    // 2. Fence.
    const fencedAt = Date.now();
    fenced = true;
    await flip(env, operator, "convex", "frozen");
    say(`Fence: the relay is frozen (settled in ${((Date.now() - fencedAt) / 1000).toFixed(1)} s).`);
    const frozen = convexRun(SOURCES[env], "fence:freeze", { by: "switch" }) as { frozen: boolean; at: number };
    if (!frozen.frozen || typeof frozen.at !== "number") throw new Error("Convex's fence didn't answer frozen.");
    say(`Fence: Convex is frozen at ${new Date(frozen.at).toISOString()} (the last write's bound).`);

    // 3. Drain: what the relay admitted before its freeze settled lands or is refused by now.
    await sleep(DRAIN_MS);
    if (!fence(env).frozen) throw new Error("Convex's fence isn't there after the drain.");
    if (hooks.frozen !== undefined) await hooks.frozen();

    // 4. Delta.
    let at = Date.now();
    const snapshot = exportOf(SOURCES[env], dir);
    const fenceRow = readFileSync(join(snapshot.dir, "fence", "documents.jsonl"), "utf8");
    if (!/"frozen":\s*true/.test(fenceRow)) throw new Error("The export doesn't carry Convex's fence: it isn't from after the cut.");
    const exportSeconds = (Date.now() - at) / 1000;
    at = Date.now();
    const delta = await deltaCopy(snapshot, target);
    const deltaSeconds = (Date.now() - at) / 1000;
    say(`Delta copied in ${deltaSeconds.toFixed(1)} s (export ${exportSeconds.toFixed(1)} s): +${delta.inserted} ~${delta.updated} -${delta.deleted}, ${delta.files} files, ${delta.numbers} table numbers ${JSON.stringify(delta.byTable)}.`);

    // 5. Diff.
    at = Date.now();
    const differences = await diff(snapshot, target, new Set(delta.fileIds));
    const diffSeconds = (Date.now() - at) / 1000;
    if (differences.length > 0) throw new Error(`The diff isn't empty (${differences.length}):\n  ${differences.slice(0, 40).join("\n  ")}`);
    say(`Diff empty in ${diffSeconds.toFixed(1)} s: every row field by field, every table number, the new files by SHA-256.`);

    // 6. Leases: the freeze so far, the flip still to settle, and the margin.
    const byMs = Date.now() + STATE_MS + 5_000 - fencedAt + LEASE_MARGIN_MS;
    const locks = (await target.db.prepare('UPDATE "editLocks" SET "until" = "until" + ? WHERE "until" >= ?').bind(byMs, fencedAt).run()).meta.changes;
    const tasks = (await target.machines.prepare('UPDATE "editTasks" SET "leaseUntil" = "leaseUntil" + ? WHERE "leaseUntil" IS NOT NULL AND "leaseUntil" >= ?').bind(byMs, fencedAt).run()).meta.changes;
    say(`Leases live at the fence extended by ${Math.round(byMs / 1000)} s: ${locks} project locks, ${tasks} farm tasks.`);

    // 7. Flip: the thaw.
    if (!fence(env).frozen) throw new Error("Convex's fence went before the flip.");
    await flip(env, operator, "frozen", "d1");
    flipped = true;
    const thawedAt = Date.now();
    const run: SwitchRun = {
      env,
      fencedAt,
      convexFencedAt: frozen.at,
      thawedAt,
      delta,
      leases: { locks, tasks, byMs },
      seconds: { fenceToThaw: (thawedAt - fencedAt) / 1000, export: exportSeconds, delta: deltaSeconds, diff: diffSeconds },
    };
    say(`Thawed: the relay and the accounts Worker answer from D1. Fence → thaw ${run.seconds.fenceToThaw.toFixed(1)} s. Convex stays frozen.`);
    const after = await backendOf(env, operator);
    if (after.state !== "d1") throw new Error(`After the flip the relay says ${after.state}.`);
    if (!fence(env).frozen) throw new Error("Convex isn't frozen after the switch.");
    mkdirSync(DIR, { recursive: true, mode: 0o700 });
    writeFileSync(join(DIR, `${env}-switch-${new Date(fencedAt).toISOString().replace(/[:.]/g, "-")}.json`), JSON.stringify({ ...run, delta: { ...run.delta, fileIds: run.delta.fileIds.length } }, null, 1));
    return run;
  } catch (error) {
    if (fenced && !flipped) {
      try {
        await callOff(env, operator, error instanceof Error ? error.message.split("\n")[0] : String(error));
      } catch (again) {
        console.error(`Calling off failed too: ${again instanceof Error ? again.message : String(again)}. Run \`switch.ts call-off --env ${env}\`.`);
      }
    }
    throw error;
  } finally {
    await target.dispose();
    rmSync(dir, { recursive: true, force: true });
  }
}

export type BackRun = { documents: number; files: number; seconds: { frozen: number; total: number } };

/**
 * The way back: frozen from d1, D1's change log into Convex `into` (the environment's own deployment unless said),
 * checked three ways (log against tables, then the import against a fresh export), and the relay on convex again.
 */
export async function runBack(env: RemoteEnvironment, operator: Operator, into: "dev" | "prod" = SOURCES[env]): Promise<BackRun> {
  const target = await remoteTarget(env, () => operator.token());
  const dir = work();
  const started = Date.now();
  try {
    const state = await backendOf(env, operator);
    if (state.state !== "d1") throw new Error(`The relay is ${state.state}: the way back starts from d1.`);
    await operator.token(TOKEN_LEFT_MS);
    await flip(env, operator, "d1", "frozen");
    const frozenAt = Date.now();
    say("Way back: the relay is frozen from d1 (reads from D1, writes wait).");

    const fromTheLog = await fromLog(target);
    const zip = join(dir, "way-back.zip");
    writeImport(fromTheLog, zip);
    const unzipped = join(dir, "way-back");
    mkdirSync(unzipped, { mode: 0o700 });
    const unzip = spawnSync("unzip", ["-q", zip, "-d", unzipped], { encoding: "utf8" });
    if (unzip.status !== 0) throw new Error(`unzip failed: ${unzip.stderr}`);
    const logged = readSnapshot(unzipped);
    const againstTables = await compare(logged, await fromTables(target));
    if (againstTables.length > 0) throw new Error(`The change log and D1's tables disagree (${againstTables.length}):\n  ${againstTables.slice(0, 40).join("\n  ")}`);
    const documents = [...fromTheLog.tables.values()].reduce((sum, lines) => sum + lines.length, 0);
    say(`Way back: the change log replayed to ${documents} documents and ${fromTheLog.files.length} files, the same as D1's tables.`);

    convexImport(into, zip);
    say(`Way back: imported into Convex ${into} (every table replaced).`);
    const exported = exportOf(into, join(dir, "after"));
    const againstConvex = await compare(logged, { tables: exported.tables, numbers: exported.numbers.filter((line) => logged.numbers.includes(line)), files: exported.files.map((file) => ({ line: file.line, id: file.id, bytes: readFileSync(file.blob), contentType: null })) });
    if (againstConvex.length > 0) throw new Error(`Convex after the import isn't the change log's (${againstConvex.length}):\n  ${againstConvex.slice(0, 40).join("\n  ")}`);
    if ((convexRun(into, "fence:state") as { frozen: boolean }).frozen) throw new Error("Convex is still frozen after the import.");
    say("Way back: Convex is the change log's, document by document and file by file, and open.");

    await flip(env, operator, "frozen", "convex");
    const back: BackRun = { documents, files: fromTheLog.files.length, seconds: { frozen: (Date.now() - frozenAt) / 1000, total: (Date.now() - started) / 1000 } };
    say(`Way back done: the relay and the accounts Worker answer from Convex. Frozen ${back.seconds.frozen.toFixed(1)} s.`);
    return back;
  } finally {
    await target.dispose();
    rmSync(dir, { recursive: true, force: true });
  }
}

/** A rehearsal's D1 and Machines emptied for the next one (rows, change log, table numbers). Never prod's. */
export async function empty(env: RemoteEnvironment, operator: Operator): Promise<void> {
  if (env === "prod") throw new Error("Prod's D1 is never emptied by a script.");
  const state = await backendOf(env, operator);
  if (state.state !== "convex") throw new Error(`The relay is ${state.state}: empty a rehearsal only once it's back on convex.`);
  const target = await remoteTarget(env, () => operator.token());
  try {
    const { SCHEMA } = await import("../../apps/relay/src/db/rows");
    for (const [name, table] of Object.entries(SCHEMA.tables)) {
      const db = table.home === "machines" ? target.machines : target.db;
      await db.prepare(`DELETE FROM "${name}"`).run();
    }
    for (const db of [target.db, target.machines]) await db.prepare('DELETE FROM "_changes"').run();
    await target.db.prepare('DELETE FROM "_tables"').run();
    say(`Emptied ${env}'s D1 and Machines object.`);
  } finally {
    await target.dispose();
  }
}

const option = (name: string) => {
  const at = process.argv.indexOf(name);
  return at >= 0 ? process.argv[at + 1] : undefined;
};

if (import.meta.main) {
  const step = process.argv[2];
  const env = option("--env") as RemoteEnvironment | undefined;
  if (env === undefined || !(env in RELAYS)) throw new Error("Say --env rehearsal|prod|dev.");
  const operator = new Operator(env);
  try {
    if (step === "reach") await reach(env);
    else if (step === "sign-in") await operator.signIn();
    else if (step === "precopy") await precopy(env, operator);
    else if (step === "switch") await runSwitch(env, operator);
    else if (step === "call-off") await callOff(env, operator, "asked");
    else if (step === "back") await runBack(env, operator, (option("--into") as "dev" | "prod" | undefined) ?? SOURCES[env]);
    else if (step === "empty") await empty(env, operator);
    else throw new Error("Say reach, sign-in, precopy, switch, call-off, back or empty.");
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  }
}
