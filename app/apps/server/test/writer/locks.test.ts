// Writer scripts join the cloud lock edits have (Nov 8 audit, item C): nine
// "(conflicted copy)" scripts on the team's Macs came from two Macs pushing
// the same scripts with no lock, and from commits whose answer was lost.

import { afterAll, afterEach, beforeAll, beforeEach, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import type { Script } from "@edit/types/writer";

import * as cloud from "../../src/writer/cloud.ts";
import * as locks from "../../src/writer/locks.ts";
import * as store from "../../src/writer/store.ts";

const X = "4a001eed-86e7-471f-b0c0-3fcc4009a771";
const Y = "9b002eed-86e7-471f-b0c0-3fcc4009a772";

const rows = new Map<string, Record<string, unknown>>();
const objects = new Map<string, Uint8Array>();
const leases = new Map<string, { holder: string; token: string; until: number }>();
/** Whether the cloud keeps locks for scripts (a Convex from before doesn't). */
let keepsLocks = true;
/** A commit done whose answer is lost on the way back. */
let loseCommit = false;
/** Lock calls in the order the cloud heard them; renewals can be made to fail. */
let lockCalls: string[] = [];
let failRenews = false;
let tokens = 0;
let server: ReturnType<typeof Bun.serve>;
let env: Record<string, string | undefined>;

const ok = (value: unknown) => Response.json({ status: "success", value });

/** A save is pushed once still this long here (2 s in Edit), and `settled` waits it out between saves. */
const SETTLE_MS = 100;
const settled = () => Bun.sleep(SETTLE_MS + 100);

beforeAll(() => {
  server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(request) {
      const url = new URL(request.url);
      if (url.pathname.startsWith("/r2/")) {
        const key = decodeURIComponent(url.pathname.slice(4));
        if (request.method === "PUT") {
          objects.set(key, new Uint8Array(await request.arrayBuffer()));
          return new Response("");
        }
        const bytes = objects.get(key);
        return bytes === undefined ? new Response("", { status: 404 }) : new Response(bytes);
      }
      const body = (await request.json()) as Record<string, any>;
      if (url.pathname === "/v1/cloud/writer/r2/url") return Response.json({ url: `${url.origin}/r2/${encodeURIComponent(body.key)}` });
      if (url.pathname === "/v1/cloud/writer/r2/delete") {
        for (const key of body.keys) objects.delete(key);
        return Response.json({});
      }
      const args = body.args ?? {};
      switch (body.path) {
        case "writer:listScripts":
          return ok([...rows.values()]);
        case "writer:getScript":
          return ok(rows.get(args.scriptId) ?? null);
        case "writer:commitScript": {
          const row = rows.get(args.scriptId);
          const rev = Number(row?.rev ?? 0);
          if (args.baseRev !== rev) return Response.json({ status: "error", errorData: { code: "conflict" } });
          rows.set(args.scriptId, { ...args, scriptId: args.scriptId, rev: rev + 1, updatedBy: args.holder });
          if (loseCommit) {
            loseCommit = false;
            return Response.json({ error: "The connection was closed before the answer came back." }, { status: 504 });
          }
          return ok({ rev: rev + 1, stale: [] });
        }
        case "edit:acquireLock": {
          lockCalls.push("acquire");
          if (!keepsLocks) return Response.json({ status: "error", errorMessage: "Uncaught Error: projectId isn't a project" });
          const lease = leases.get(args.projectId);
          if (lease !== undefined && lease.until > Date.now() && lease.holder !== args.holder && args.force !== true) return ok({ acquired: false, heldBy: lease.holder, until: lease.until });
          const token = `t${++tokens}`;
          leases.set(args.projectId, { holder: args.holder, token, until: Date.now() + 120_000 });
          return ok({ acquired: true, token, until: Date.now() + 120_000 });
        }
        case "edit:renewLock": {
          lockCalls.push("renew");
          if (failRenews) return Response.json({ error: "socket closed" }, { status: 504 });
          const lease = leases.get(args.projectId);
          if (lease === undefined || lease.token !== args.lockToken) return ok({ renewed: false, heldBy: lease?.holder ?? null, until: lease?.until ?? null });
          lease.until = Date.now() + 120_000;
          return ok({ renewed: true, until: lease.until });
        }
        case "edit:releaseLock": {
          const lease = leases.get(args.projectId);
          if (lease?.token === args.lockToken) leases.delete(args.projectId);
          return ok({ released: lease?.token === args.lockToken });
        }
      }
      return Response.json({ status: "error", errorData: { message: `no ${body.path}` } });
    },
  });
  env = { url: process.env.EDIT_RELAY_URL, token: process.env.EDIT_RELAY_TOKEN };
  process.env.EDIT_RELAY_URL = `http://127.0.0.1:${server.port}`;
  process.env.EDIT_RELAY_TOKEN = "test";
});

afterAll(async () => {
  await server.stop(true);
  for (const [name, value] of [["EDIT_RELAY_URL", env.url], ["EDIT_RELAY_TOKEN", env.token]] as const) {
    if (value === undefined) delete process.env[name];
    else process.env[name] = value;
  }
});

beforeEach(() => {
  rows.clear();
  objects.clear();
  leases.clear();
  keepsLocks = true;
  loseCommit = false;
  lockCalls = [];
  failRenews = false;
  locks.resetForTests();
  cloud.settleForTests(SETTLE_MS);
  // The cloud's waits after a refusal are kept by script id for the whole
  // process: cloud_sync.test.ts ends with this file's X (the same id) still
  // waiting, and run before this file (CI's Mac order) nothing here pushed.
  cloud.tryAllAgain();
});

afterEach(() => {
  store.hooks.mayWrite = () => {};
  locks.resetForTests();
  cloud.settleForTests(null);
});

const script = (id: string, title: string, change: Partial<Script> = {}): Script =>
  ({ id, title, sourceKind: "drive", sourceUrl: "", originalPath: "", status: "ready", stage: "ready", progress: 100, error: null, durationMs: 0, revision: 1, createdAt: 0, updatedAt: 0, overview: [], proxyPath: null, words: [], clips: [], ...change }) as Script;

/** A Mac's data folder holding these scripts, never synced. */
function mac(...scripts: Script[]): string {
  const data = fs.mkdtempSync(join(os.tmpdir(), "edit-writer-locks-"));
  for (const one of scripts) store.write(store.scriptDir(data, one.id), one);
  return data;
}

/** One sync round on `data` as `holder` (a Mac of its own: its locks are its own). */
async function syncAs(data: string, holder: string): Promise<void> {
  locks.resetForTests();
  locks.start(data, () => false);
  store.hooks.mayWrite = locks.mayWrite;
  cloud.useHolderForTests(holder);
  await cloud.syncOnceForTests(data);
}

const copies = (data: string): string[] => store.ids(data).filter((id) => id !== X && id !== Y).map((id) => store.read(store.scriptDir(data, id)).title);

/** The "Not synced" versions of script `id` here: each one's title, as kept. */
const kept = (data: string, id: string): string[] => {
  const dir = join(store.scriptDir(data, id), "versions");
  const index = fs.existsSync(join(dir, "index.json")) ? (JSON.parse(fs.readFileSync(join(dir, "index.json"), "utf8")) as { id: string; author: string }[]) : [];
  return index.filter((version) => version.author === "kept").map((version) => (JSON.parse(fs.readFileSync(join(dir, `${version.id}.json`), "utf8")) as Script).title);
};

test("two Macs changing different scripts keep no copies, and each gets the other's", { timeout: 20_000 }, async () => {
  const a = mac(script(X, "Predator Tutor"));
  const b = mac(script(Y, "Female Police Captain"));
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  await syncAs(b, "Marc's Mac #bbbbbbbbbbbb");
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  // Both change their own again.
  store.update(store.scriptDir(a, X), (one) => void (one.title = "Predator Tutor 2"));
  store.update(store.scriptDir(b, Y), (one) => void (one.title = "Female Police Captain 2"));
  await settled();
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  await syncAs(b, "Marc's Mac #bbbbbbbbbbbb");
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  expect(copies(a)).toEqual([]);
  expect(copies(b)).toEqual([]);
  expect(store.read(store.scriptDir(a, Y)).title).toBe("Female Police Captain 2");
  expect(store.read(store.scriptDir(b, X)).title).toBe("Predator Tutor 2");
});

test("two Macs changing the same script with no lock to stop them: the overtaken one is a version of it, on both Macs, never a copy", { timeout: 20_000 }, async () => {
  keepsLocks = false;
  const a = mac(script(X, "Predator Tutor"));
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  const b = mac();
  await syncAs(b, "Marc's Mac #bbbbbbbbbbbb");
  await settled();
  store.update(store.scriptDir(a, X), (one) => void (one.title = "Sphe's version"));
  store.update(store.scriptDir(b, X), (one) => void (one.title = "Marc's version"));
  await settled();
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  await syncAs(b, "Marc's Mac #bbbbbbbbbbbb");
  await syncAs(b, "Marc's Mac #bbbbbbbbbbbb");
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  await syncAs(b, "Marc's Mac #bbbbbbbbbbbb");
  // Marc's, overtaken, is a "Not synced" version of the script: no script of its own.
  expect(copies(b)).toEqual([]);
  expect(kept(b, X)).toEqual(["Marc's version"]);
  await settled();
  await syncAs(b, "Marc's Mac #bbbbbbbbbbbb");
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  // Pushed with the script's versions, so Sphe's Mac has it too.
  expect(copies(a)).toEqual([]);
  expect(kept(a, X)).toEqual(["Marc's version"]);
  expect(store.read(store.scriptDir(b, X)).title).toBe("Sphe's version");
});

test("a script another computer holds is read-only here, and Take over makes it ours", async () => {
  const a = mac(script(X, "Predator Tutor"));
  locks.start(a, () => false);
  store.hooks.mayWrite = locks.mayWrite;
  cloud.useHolderForTests("Sphe's Mac #aaaaaaaaaaaa");
  // Marc has it open on his Mac.
  leases.set(`writer-${X}`, { holder: "Marc's Mac #bbbbbbbbbbbb", token: "theirs", until: Date.now() + 120_000 });
  locks.viewing(X, "page");
  await cloud.syncOnceForTests(a);
  expect(locks.status(X)).toEqual({ holder: "Marc's Mac", writable: false });
  expect(() => store.update(store.scriptDir(a, X), (one) => void (one.title = "mine"))).toThrow("Marc's Mac is editing this script");
  expect(rows.get(X)).toBeUndefined();
  expect(await locks.takeOver(X, "Sphe's Mac #aaaaaaaaaaaa")).toEqual({ holder: null, writable: true });
  expect(leases.get(`writer-${X}`)!.holder).toBe("Sphe's Mac #aaaaaaaaaaaa");
  store.update(store.scriptDir(a, X), (one) => void (one.title = "mine"));
  await settled();
  await cloud.syncOnceForTests(a);
  expect(rows.get(X)!.title).toBe("mine");
  // Closed here: the lock goes once nothing's left to push and the push's linger is over.
  locks.closed(X, "page");
  await locks.round("Sphe's Mac #aaaaaaaaaaaa", () => false);
  expect(leases.has(`writer-${X}`)).toBe(false);
});


test("a renewal due goes before the round's pushes, and its failure pauses writes only once the lease margin is gone", async () => {
  const a = mac(script(X, "Predator Tutor"));
  // A lock kept from before a restart: renewed before anything else. The script has a change to push behind it.
  fs.mkdirSync(join(a, "cloud"), { recursive: true });
  fs.writeFileSync(join(a, "cloud", "locks.json"), JSON.stringify({ [X]: "kept" }));
  leases.set(`writer-${X}`, { holder: "Sphe's Mac #aaaaaaaaaaaa", token: "kept", until: Date.now() + 120_000 });
  store.update(store.scriptDir(a, X), (one) => void (one.title = "Predator Tutor 2"));
  await settled();
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  expect(lockCalls[0]).toBe("renew");
  expect(rows.get(X)!.title).toBe("Predator Tutor 2");

  // Renewal failures are tracked on their own retry; once the safe margin is gone a write is refused as retryable,
  // and the next successful renewal lets it through.
  fs.writeFileSync(join(a, "cloud", "locks.json"), JSON.stringify({ [X]: "kept" }));
  leases.set(`writer-${X}`, { holder: "Sphe's Mac #aaaaaaaaaaaa", token: "kept", until: Date.now() + 120_000 });
  locks.resetForTests();
  locks.start(a, () => false);
  failRenews = true;
  await locks.renewals("Sphe's Mac #aaaaaaaaaaaa");
  expect(locks.status(X).writable).toBe(true);
  locks.unrenewedForTests(X, 110_000);
  expect(() => locks.mayWrite(X)).toThrow(/lease may have lapsed|resumes by itself/);
  failRenews = false;
  await locks.renewals("Sphe's Mac #aaaaaaaaaaaa");
  expect(() => locks.mayWrite(X)).not.toThrow();
});

test("a commit whose answer was lost is this Mac's own save, never a copy", { timeout: 20_000 }, async () => {
  const a = mac(script(X, "Predator Tutor"));
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  store.update(store.scriptDir(a, X), (one) => void (one.title = "Predator Tutor, edited"));
  await settled();
  loseCommit = true;
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa").catch(() => undefined);
  expect(rows.get(X)!.rev).toBe(2);
  // Changed again before the next round (the next start): its body isn't the cloud's any more.
  store.update(store.scriptDir(a, X), (one) => void (one.title = "Predator Tutor, edited again"));
  await settled();
  cloud.tryAllAgain();
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  await syncAs(a, "Sphe's Mac #aaaaaaaaaaaa");
  // Taken as its own save, then the newer change pushed on top: no copy.
  expect(copies(a)).toEqual([]);
  expect(rows.get(X)!.rev).toBe(3);
  expect(rows.get(X)!.title).toBe("Predator Tutor, edited again");
});
