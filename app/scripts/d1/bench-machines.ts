import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { STATE_MS } from "../../apps/relay/src/db/backend";
import type { D1 } from "../../apps/relay/src/db/d1";
import { encode } from "../../apps/relay/src/db/ids";
import { local, migrate, MIGRATIONS, relayInWorkerd } from "../../apps/relay/src/db/local";
import { machinesD1, type SqlAnswer } from "../../apps/relay/src/db/machines/remote";
import { SCHEMA } from "../../apps/relay/src/db/rows";
import { diff, load } from "./load";
import { compare, fromLog } from "./reverse";
import { beat, chunk, JJ, SPHE, task } from "./scenarios/_machines";
import type { Snapshot } from "./snapshot";

/**
 * The real `Machines` object in workerd (Miniflare), on its own SQLite with the relay's D1 beside it: its tables made
 * on the first d1 call (DO SQLite takes the migrations and the change-log triggers), the table numbers copied from
 * D1, a kick's denial record written to D1 with nothing left to finish, and the benchmark D1_REWRITE.md asks for
 * ("whether one `Machines` object keeps up with every machine's heartbeats and a 1000-chunk split"): every machine's
 * heartbeat, one after another and all at once, and a 1000-chunk split with the claims, renewals and finishes that
 * follow it, each timed, first alone and then with every Edit's socket watching (each machine's work and support
 * commands, and the export's chunks), as the object runs in use. Then the switch's loader into the object through its
 * SQL route (db/machines/remote.ts), diffed, and the way back read from the object's change log; writes refused once
 * the backend state is d1. Exit 1 when a check fails.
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

  // Every Edit's socket, as in use: each machine watches its work (mine) and its support commands (pending), and the
  // machine running the export watches its chunks (task). Every committed write reads each watch again, so the
  // timings from here on carry that cost.
  const token = (who: Who) => `x.${Buffer.from(JSON.stringify(who)).toString("base64url")}.y`;
  let pushes = 0;
  const sockets: { close(): void }[] = [];
  const open = async (watches: { area: string; name: string; args: Record<string, unknown> }[]) => {
    const response = await stub.fetch("https://machines/socket", { headers: { upgrade: "websocket", "x-edit-sub": JJ.sub, "x-edit-token": token(JJ), "x-edit-backend": "d1" } });
    const socket = (response as unknown as { webSocket: { accept(): void; send(text: string): void; close(): void; addEventListener(type: "message", fn: (event: { data: unknown }) => void): void } | null }).webSocket;
    if (socket === null) throw new Error(`no socket: ${response.status}`);
    socket.accept();
    let first = 0;
    const answered = new Promise<void>((resolve) =>
      socket.addEventListener("message", (event) => {
        // Not parsed: this process's own time on 300 KB answers would count against the object's.
        if (!String(event.data).startsWith('{"t":"value"')) return;
        pushes++;
        if (++first === watches.length) resolve();
      }),
    );
    watches.forEach((watch, i) => socket.send(JSON.stringify({ t: "sub", id: `w${i}`, ...watch })));
    sockets.push(socket);
    await answered;
  };
  for (const [i, id] of machineIds.entries()) await open([{ area: "farm", name: "mine", args: { machineId: id } }, { area: "support", name: "pending", args: { deviceId: `dev-${i + 1}`, kinds: ["update", "diagnostics", "resume", "run"] } }]);
  await open([{ area: "farm", name: "task", args: { task: "task-1" } }]);
  check(pushes === machineIds.length * 2 + 1, `${sockets.length} sockets open, ${machineIds.length * 2 + 1} watches answered at once`);
  pushes = 0;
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
  const busyBursts: number[] = [];
  for (let round = 0; round < 3; round++) {
    const at = performance.now();
    await Promise.all(machineIds.map((id) => call(JJ, "editFarm:heartbeat", beat(id))));
    busyBursts.push(performance.now() - at);
  }
  console.log(`with every socket watching: all ${MACHINES} heartbeats at once, the whole round ${stats(busyBursts)}; ${pushes} answers pushed in all`);
  check(Math.max(...busyBursts) < HEARTBEAT_MS / 10, `with every socket watching, every machine's heartbeats take under a tenth of the ${HEARTBEAT_MS / 1000} s between them`);
  for (const socket of sockets) socket.close();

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

  // The switch's loader into a fresh object through its SQL route, diffed, and the way back from its change log.
  const loading = ns.get(ns.idFromName("machines-load"));
  const send = async (statements: unknown[]) => {
    const response = await loading.fetch("https://machines/sql", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ statements }) });
    const body = (await response.json()) as { answers?: SqlAnswer[]; error?: string };
    if (!response.ok || body.answers === undefined) throw new Error(`${response.status} ${body.error ?? ""}`);
    return body.answers;
  };
  const number = (name: string) => 10_001 + names.indexOf(name);
  let n = 0;
  // As Convex exports a document: every number a float64, so a whole one is written `6.0`.
  const exported = (value: unknown): string =>
    typeof value === "number" ? (Number.isInteger(value) ? `${value}.0` : String(value)) : Array.isArray(value) ? `[${value.map(exported).join(",")}]` : value !== null && typeof value === "object" ? `{${Object.entries(value).filter(([, item]) => item !== undefined).map(([key, item]) => `${JSON.stringify(key)}:${exported(item)}`).join(",")}}` : JSON.stringify(value);
  const doc = (table: string, fields: Record<string, unknown>) => exported({ _id: encode(number(table), Uint8Array.from({ length: 16 }, (_, i) => (n * 7 + i) & 0xff)), _creationTime: 1_800_000_000_000 + n++ + 0.5, ...fields });
  const snapshot: Snapshot = {
    numbers: names.filter((name) => name !== "_storage").map((name) => JSON.stringify({ name, id: number(name) })),
    files: [],
    tables: new Map([
      ["editMachines", [doc("editMachines", { ...beat("mac-9"), owner: "person-jj", ownerName: "JJ", status: "up", running: ["task-9"], lastSeen: 1_800_000_000_000, speeds: { exportSpv: 0.05 } })]],
      ["editTasks", [doc("editTasks", { ...task(9), owner: "person-jj", state: "running", machine: "mac-9", leaseUntil: 1_800_000_090_000, attempts: 1, tried: ["mac-8"], needs: "heavy", createdAt: 1_800_000_000_000, updatedAt: 1_800_000_000_000.25, progress: 0.5 })]],
      ["editTaskLogs", [doc("editTaskLogs", { taskId: "task-9", at: 1_800_000_000_001, machine: "mac-9", line: "started" })]],
      ["editSupportDevices", [doc("editSupportDevices", { deviceId: "dev-9", owner: "person-jj", label: "JJ's Mac", build: "nightly-120", enabled: true, updatedAt: 1_800_000_000_000, kicked: false })]],
      ["editSupportCommands", [doc("editSupportCommands", { commandId: "cmd-9", deviceId: "dev-9", owner: "person-jj", operator: "person-sphe", kind: "run", payload: "{}", state: "pending", createdAt: 1_800_000_000_000, expiresAt: 1_800_000_600_000 })]],
    ]),
  };
  const fresh = await local();
  try {
    const target = { db: fresh.db, machines: machinesD1(send), r2: fresh.r2 };
    const counts = await load(snapshot, target);
    check(counts.editTasks === 1 && counts.editSupportCommands === 1, `the loader filled the object through its SQL route (${JSON.stringify(counts)})`);
    const differences = await diff(snapshot, target);
    check(differences.length === 0, `the object's rows are the snapshot's, field by field${differences.length > 0 ? `: ${differences.slice(0, 5).join("; ")}` : ""}`);
    const back = await compare(snapshot, await fromLog(target));
    check(back.length === 0, `the way back from the object's change log is the snapshot${back.length > 0 ? `: ${back.slice(0, 5).join("; ")}` : ""}`);
    const backend = (await mf.getDurableObjectNamespace("BACKEND")).get((await mf.getDurableObjectNamespace("BACKEND")).idFromName("backend"));
    for (const [from, to] of [["convex", "frozen"], ["frozen", "d1"]]) await backend.fetch("https://backend/flip", { method: "POST", body: JSON.stringify({ from, to, by: "bench", at: 1, missing: [] }) });
    // Each isolate reads the state at most every STATE_MS: the flip has taken effect everywhere after it (settledAt).
    await Bun.sleep(STATE_MS + 100);
    const refused = await loading.fetch("https://machines/sql", { method: "POST", body: JSON.stringify({ statements: [{ sql: 'DELETE FROM "editTaskLogs"', params: [] }] }) });
    const read = await target.machines.prepare('SELECT COUNT(*) AS n FROM "editTaskLogs"').first<{ n: number }>();
    check(refused.status === 409 && read?.n === 1, `on d1 the object's SQL route reads (${read?.n} log line) but refuses writes (${refused.status})`);
  } finally {
    await fresh.dispose();
  }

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
