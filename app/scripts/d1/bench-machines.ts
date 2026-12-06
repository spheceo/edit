import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import type { D1 } from "../../apps/relay/src/db/d1";
import { migrate, MIGRATIONS, relayInWorkerd } from "../../apps/relay/src/db/local";
import { SCHEMA } from "../../apps/relay/src/db/rows";
import { beat, chunk, JJ, SPHE, task } from "./scenarios/_machines";

/**
 * The real `Machines` object in workerd (Miniflare), on its own SQLite with the relay's D1 beside it: its tables made
 * on the first d1 call (DO SQLite takes the migrations and the change-log triggers), the table numbers copied from
 * D1, a kick's denial record written to D1 with nothing left to finish, and the benchmark D1_REWRITE.md asks for
 * ("whether one `Machines` object keeps up with every machine's heartbeats and a 1000-chunk split"): every machine's
 * heartbeat, one after another and all at once, and a 1000-chunk split with the claims, renewals and finishes that
 * follow it, each timed. Exit 1 when a check fails.
 *
 *   bun scripts/d1/bench-machines.ts [machines=60] [rounds=10]
 */

const MACHINES = Number(process.argv[2] ?? 60);
const ROUNDS = Number(process.argv[3] ?? 10);
/** Edit heartbeats every 15 s; one object keeps up while a round of every machine's takes well under that. */
const HEARTBEAT_MS = 15_000;

const relay = join(import.meta.dirname, "../../apps/relay/src/index.ts");
const out = mkdtempSync(join(tmpdir(), "edit-bench-machines-"));
const built = await Bun.build({ entrypoints: [relay], outdir: out, target: "browser", format: "esm", external: ["cloudflare:*"], minify: false });
if (!built.success) throw new Error(built.logs.map(String).join("\n"));

const mf = relayInWorkerd(readFileSync(join(out, "index.js"), "utf8"));

const failures: string[] = [];
const check = (ok: boolean, what: string) => {
  if (!ok) failures.push(what);
  console.log(`${ok ? "ok  " : "FAIL"} ${what}`);
};

try {
  const db = (await mf.getD1Database("DB")) as unknown as D1;
  await migrate(db, MIGRATIONS);
  const names = Object.keys(SCHEMA.tables);
  await db.batch(names.map((name, i) => db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, 10_001 + i)));

  const ns = await mf.getDurableObjectNamespace("MACHINES");
  const stub = ns.get(ns.idFromName("machines"));
  type Who = { sub: string; admin: boolean; perms: string[]; name?: string };
  const call = async (who: Who, name: string, args: Record<string, unknown>, kind: "query" | "mutation" = "mutation") => {
    const [area, fn] = name.split(":") as [string, string];
    const response = await stub.fetch("https://machines/call", {
      method: "POST",
      headers: { "content-type": "application/json", "x-edit-backend": "d1", "x-edit-caller": JSON.stringify(who) },
      body: JSON.stringify({ area: area === "editFarm" ? "farm" : "support", kind, name: fn, args }),
    });
    const answer = (await response.json()) as { status?: string; value?: unknown; errorMessage?: string; error?: string };
    if (response.status !== 200) throw new Error(`${name}: ${response.status} ${JSON.stringify(answer)}`);
    return answer;
  };
  const timed = async <T>(fn: () => Promise<T>) => {
    const at = performance.now();
    const value = await fn();
    return { value, ms: performance.now() - at };
  };
  const stats = (all: number[]) => {
    const sorted = [...all].sort((a, b) => a - b);
    const at = (p: number) => sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))]!.toFixed(2);
    return `n=${sorted.length} median ${at(0.5)} ms, p95 ${at(0.95)} ms, max ${sorted.at(-1)!.toFixed(2)} ms`;
  };

  // Before the switch the object answers nothing of its own.
  const before = await stub.fetch("https://machines/call", { method: "POST", headers: { "x-edit-backend": "convex", "x-edit-caller": JSON.stringify(JJ) }, body: "{}" });
  check(before.status === 409, "convex: the object's own store refuses calls (409)");

  // The farm: every machine heartbeats.
  const machineIds = Array.from({ length: MACHINES }, (_, i) => `mac-${i + 1}`);
  const first = await call(JJ, "editFarm:heartbeat", beat(machineIds[0]!));
  check(first.status === "success", `d1: the first heartbeat made the object's tables in DO SQLite (${JSON.stringify(first).slice(0, 80)})`);
  const sequential: number[] = [];
  const rounds: number[] = [];
  for (let round = 0; round < ROUNDS; round++) {
    const at = performance.now();
    for (const id of machineIds) sequential.push((await timed(() => call(JJ, "editFarm:heartbeat", beat(id)))).ms);
    rounds.push(performance.now() - at);
  }
  console.log(`heartbeats one after another: ${stats(sequential)}; a round of all ${MACHINES}: ${stats(rounds)}`);
  const burst: number[] = [];
  const bursts: number[] = [];
  for (let round = 0; round < ROUNDS; round++) {
    const at = performance.now();
    const all = await Promise.all(machineIds.map((id) => timed(() => call(JJ, "editFarm:heartbeat", beat(id)))));
    bursts.push(performance.now() - at);
    burst.push(...all.map((one) => one.ms));
    check(
      all.every((one) => one.value.status === "success"),
      `round ${round + 1}: all ${MACHINES} heartbeats at once answered`,
    );
  }
  console.log(`heartbeats all at once: each ${stats(burst)}; the whole round ${stats(bursts)}`);
  check(Math.max(...bursts) < HEARTBEAT_MS / 10, `every machine's heartbeats take under a tenth of the ${HEARTBEAT_MS / 1000} s between them`);

  // A 1000-chunk split, and the work that follows it.
  await call(JJ, "editFarm:create", task(1, { pinned: "mac-1" }));
  const claimed = await call(JJ, "editFarm:claim", { machineId: "mac-1", small: true, heavy: true });
  check((claimed.value as { taskId?: string } | null)?.taskId === "task-1", "mac-1 claimed the export");
  const chunks = Array.from({ length: 1000 }, (_, i) => chunk("task-1", i + 1));
  const split = await timed(() => call(JJ, "editFarm:split", { machineId: "mac-1", taskId: "task-1", encoder: "sw-x264", build: "nightly-120", chunks }));
  check(split.value.status === "success", `the 1000-chunk split in one transaction: ${split.ms.toFixed(1)} ms`);
  const view = await timed(() => call(JJ, "editFarm:task", { task: "task-1" }, "query"));
  const chunkCount = (view.value.value as { chunks?: { total?: number } } | null)?.chunks?.total;
  check(chunkCount === 1000, `editFarm:task reads the export with its ${chunkCount} chunks: ${view.ms.toFixed(1)} ms`);
  const mine = await timed(() => call(JJ, "editFarm:mine", { machineId: "mac-2" }, "query"));
  console.log(`editFarm:mine with 1000 chunks waiting: ${mine.ms.toFixed(1)} ms`);
  const beatsBusy: number[] = [];
  for (const id of machineIds) beatsBusy.push((await timed(() => call(JJ, "editFarm:heartbeat", beat(id)))).ms);
  console.log(`heartbeats with 1000 chunks waiting: ${stats(beatsBusy)}`);
  const claims: number[] = [];
  const finishes: number[] = [];
  let finished = 0;
  for (let i = 0; i < 200; i++) {
    const machineId = machineIds[1 + (i % (machineIds.length - 1))]!;
    const got = await timed(() => call(JJ, "editFarm:claim", { machineId, small: true, heavy: true }));
    claims.push(got.ms);
    const taskId = (got.value.value as { taskId?: string } | null)?.taskId;
    if (taskId === undefined) continue;
    finishes.push((await timed(() => call(JJ, "editFarm:finish", { machineId, taskId, ok: true, result: "{}" }))).ms);
    finished++;
  }
  console.log(`chunk claims with up to 1000 waiting: ${stats(claims)}; finishes: ${finishes.length === 0 ? "none" : stats(finishes)}`);
  check(finished > 0, `${finished} chunks claimed and finished by the other machines`);
  const cancel = await timed(() => call(JJ, "editFarm:cancel", { task: "task-1" }));
  check(cancel.value.status === "success", `cancelling the export ends its chunks left in one transaction: ${cancel.ms.toFixed(1)} ms`);

  // A kick: the denial record in D1, the machine's own effects in the object, nothing left to finish.
  const kick = await call(SPHE, "editFarm:machine", { machine: "mac-3", action: "kick" });
  check(kick.status === "success", `an admin kicks mac-3 (${JSON.stringify(kick).slice(0, 80)})`);
  const denial = await db.prepare('SELECT "machine" FROM "accountKicked" WHERE "machine" = ?').bind("mac-3").first<{ machine: string }>();
  check(denial?.machine === "mac-3", "the denial record is in D1 (accountKicked)");
  const kickedBeat = await call(JJ, "editFarm:heartbeat", beat("mac-3"));
  check(kickedBeat.status === "error", `a kicked machine's heartbeat is refused (${kickedBeat.errorMessage ?? ""})`);
  const changes = await db.prepare('SELECT COUNT(*) AS n FROM "_changes" WHERE "tbl" = ?').bind("accountKicked").first<{ n: number }>();
  check((changes?.n ?? 0) === 1, "the denial's change-log entry is in D1, from the same batch");
  const unkick = await call(SPHE, "editFarm:machine", { machine: "mac-3", action: "unkick" });
  const gone = await db.prepare('SELECT COUNT(*) AS n FROM "accountKicked"').first<{ n: number }>();
  check(unkick.status === "success" && gone?.n === 0, "unkicked: the denial record removed from D1");

  // Remote support through the same object.
  await call(JJ, "editSupport:register", { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-120", enabled: true });
  await call(SPHE, "editSupport:requestAction", { deviceId: "dev-1", commandId: "cmd-1", kind: "diagnostics" });
  const pending = await call(JJ, "editSupport:pending", { deviceId: "dev-1", kinds: ["diagnostics"] }, "query");
  check(Array.isArray(pending.value) && pending.value.length === 1, "remote support: the command is pending for its device");

  // A different backend state closes nothing it shouldn't and refuses calls again.
  const frozen = await stub.fetch("https://machines/call", { method: "POST", headers: { "x-edit-backend": "frozen", "x-edit-caller": JSON.stringify(JJ) }, body: "{}" });
  check(frozen.status === 409, "told frozen: the object refuses calls (the relay answers 503 before reaching it)");
} finally {
  await mf.dispose();
  rmSync(out, { recursive: true, force: true });
}

if (failures.length > 0) {
  console.log(`\n${failures.length} failed:\n  ${failures.join("\n  ")}`);
  process.exit(1);
}
