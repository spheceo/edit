// The move off Convex, step 3's ideas, thumbnails and Writer area (D1_REWRITE.md): every function of accounts'
// convex/ideas.ts, thumbnails.ts, writer.ts and writerSupport.ts has a D1 port, each proved against Convex by the
// scenarios (scripts/d1/scenarios/ideas.ts, thumbnails.ts, thumbnail-assets.ts, writer.ts, writer-changes.ts,
// writer-changes-full.ts, writer-support.ts and the review's ideas-writer-edges.ts, writer-support-edges.ts: run here against convex-test when the accounts repo is beside this
// checkout, as on the porter's machine; on D1 alone, without a crash, everywhere). The relay's ideas and Script
// mode routes answer from them while the backend state is d1 (and only then), each write's change log row in its
// own transaction; two saves racing from one revision give one save and one conflict, never a lost update.

import { execFile } from "node:child_process";
import { join } from "node:path";

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { PAUSED_MESSAGE } from "../../../relay/src/cloud";
import { Backend, forgetBackend, type BackendNamespace } from "../../../relay/src/db/backend";
import { forwardedFunctions } from "../../../relay/src/db/forwarded";
import { local, type Local } from "../../../relay/src/db/local";
import type { PortCtx } from "../../../relay/src/db/port-kit";
import { answerOf, missingPorts } from "../../../relay/src/db/ports";
import { SCHEMA } from "../../../relay/src/db/rows";
import { IDEA_FUNCTIONS } from "../../../relay/src/ideas";
import relay, { type Env } from "../../../relay/src/index";
import { forgetScripts, WRITER_FUNCTIONS } from "../../../relay/src/writer_cloud";
import { accountsDir } from "../../../../scripts/d1/paths";
import { onD1, type Scenario } from "../../../../scripts/d1/scenarios/runner";
import ideas from "../../../../scripts/d1/scenarios/ideas";
import thumbnailAssets from "../../../../scripts/d1/scenarios/thumbnail-assets";
import thumbnails from "../../../../scripts/d1/scenarios/thumbnails";
import writer from "../../../../scripts/d1/scenarios/writer";
import writerChanges from "../../../../scripts/d1/scenarios/writer-changes";
import writerChangesFull from "../../../../scripts/d1/scenarios/writer-changes-full";
import writerSupport from "../../../../scripts/d1/scenarios/writer-support";
import ideasWriterEdges from "../../../../scripts/d1/scenarios/ideas-writer-edges";
import writerSupportEdges from "../../../../scripts/d1/scenarios/writer-support-edges";

const SCENARIOS: Scenario[] = [ideas, thumbnails, thumbnailAssets, writer, writerChanges, writerChangesFull, writerSupport, ideasWriterEdges, writerSupportEdges];
const SCENARIO_DIR = join(import.meta.dirname, "../../../../scripts/d1/scenarios");

/** Every exported function of the area's Convex modules (accounts' convex/), by name. */
const AREA = [
  ...["list", "get", "commit", "remove"].map((name) => `ideas:${name}`),
  ...["list", "get", "commit", "remove", "listAssets", "putAsset", "removeAsset"].map((name) => `thumbnails:${name}`),
  ...["listScripts", "scriptChanges", "getScript", "commitScript", "deleteScript", "setHandoff", "clearRestore"].map((name) => `writer:${name}`),
  ...["register", "devices", "claimed", "pending", "requestAction", "claim", "finish", "history"].map((name) => `writerSupport:${name}`),
];

describe("the ideas, thumbnails and Writer area on D1", () => {
  it("has a port of every function, and every one the relay forwards here", () => {
    expect(missingPorts(AREA)).toEqual([]);
    expect(missingPorts([...IDEA_FUNCTIONS.keys(), ...Object.keys(WRITER_FUNCTIONS).filter((path) => path.startsWith("writer:"))])).toEqual([]);
    expect(missingPorts(forwardedFunctions().filter((path) => /^(ideas|thumbnails|writer|writerSupport):/.test(path)))).toEqual([]);
  });

  it("has a scenario calling every function", () => {
    const called = new Set(SCENARIOS.flatMap((s) => s.steps.map((step) => step.call)));
    expect(AREA.filter((path) => !called.has(path))).toEqual([]);
  });

  // The runner swaps Date.now and crypto for convex-test, which Bun allows and this runner's Node doesn't: run.ts in Bun.
  it.skipIf(accountsDir() === null)("is the same on Convex and D1 in every scenario: answers, refusals, rows, effects", async () => {
    const run = await new Promise<{ code: number | null; out: string }>((done) => {
      execFile("bun", [join(SCENARIO_DIR, "run.ts"), ...SCENARIOS.map((s) => s.name)], { maxBuffer: 64 * 1024 * 1024 }, (error, stdout) => done({ code: error === null ? 0 : (error.code as number | null), out: stdout }));
    });
    const lines = run.out.split("\n").filter((line) => SCENARIOS.some((s) => line.startsWith(`${s.name}: `)));
    expect(lines.filter((line) => !line.includes(": the same on Convex and D1"))).toEqual([]);
    expect(lines).toHaveLength(SCENARIOS.length);
    expect(run.code).toBe(0);
  }, 300_000);

  for (const s of SCENARIOS) {
    it(`${s.name}: runs on D1 without a crash`, async () => {
      const run = await onD1(s);
      expect(run.outcomes.filter((outcome) => "crashed" in outcome)).toEqual([]);
    }, 120_000);
  }
});

// ---------------------------------------------------------------- the relay's routes by backend state

let IVY = "";
let BO = "";
let WRITER = "";
let FOIA = "";
beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  const sign = (claims: Record<string, unknown>, sub: string) => new SignJWT({ name: sub, ...claims }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject(sub).setIssuedAt().setExpirationTime("1h").sign(privateKey);
  IVY = await sign({ perms: ["use", "ideas.interrogation"], admin: false }, "person-i");
  BO = await sign({ perms: ["use", "ideas.bodycam"], admin: false }, "person-b");
  WRITER = await sign({ perms: ["use", "scripts.interrogation"], admin: false }, "person-w");
  FOIA = await sign({ perms: ["use", "scripts.foia"], admin: false }, "person-f");
  vi.spyOn(console, "log").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});

const BASE = { CONVEX_URL: "https://example.convex.cloud/", CONVEX_SERVICE_TOKEN: "service-token-".padEnd(40, "s") };
const TABLES = ["ideas", "thumbnails", "thumbnailAssets", "writerScripts", "writerSupportDevices", "writerSupportCommands"];

function backendObject() {
  const values = new Map<string, unknown>();
  const object = new Backend({ storage: { get: async <T,>(key: string) => structuredClone(values.get(key)) as T | undefined, put: async (key: string, value: unknown) => void values.set(key, structuredClone(value)) } });
  const namespace: BackendNamespace = { idFromName: () => "backend", get: () => object };
  return { object, namespace };
}
const flip = (object: Backend, from: string, to: string) => object.fetch(new Request("https://backend/flip", { method: "POST", body: JSON.stringify({ from, to, by: "person-a", at: 1000, missing: [] }) }));

describe("the relay's ideas and Script mode routes by backend state", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
    const names = Object.keys(SCHEMA.tables);
    await d1.db.batch(TABLES.map((name) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, 10_001 + names.indexOf(name))));
  }, 60_000);
  afterAll(() => d1?.dispose());
  afterEach(() => {
    vi.unstubAllGlobals();
    forgetBackend();
    forgetScripts();
  });

  const withState = async (state: "convex" | "frozen" | "d1") => {
    const { object, namespace } = backendObject();
    if (state !== "convex") await flip(object, "convex", "frozen");
    if (state === "d1") await flip(object, "frozen", "d1");
    return { ...BASE, BACKEND: namespace, DB: d1.db } as unknown as Env;
  };
  const post = (env: Env, path: string, token: string, kind: string, fn: string, args: Record<string, unknown> = {}) =>
    relay.fetch(new Request(`https://relay.test${path}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify({ kind, path: fn, args }) }), env);
  const idea = (env: Env, token: string, kind: string, fn: string, args: Record<string, unknown> = {}) => post(env, "/v1/ideas/convex", token, kind, fn, args);
  const script = (env: Env, token: string, kind: string, fn: string, args: Record<string, unknown> = {}) => post(env, "/v1/cloud/writer/convex", token, kind, fn, args);
  const logged = async (table: string) => (await d1.db.prepare('SELECT "op", "row" FROM "_changes" WHERE "tbl" = ? ORDER BY "seq"').bind(table).all<{ op: string; row: string | null }>()).results;

  it("while convex, sends ideas and scripts to Convex as before", async () => {
    const upstream = vi.fn(async () => Response.json({ status: "success", value: { rev: 1 } }));
    vi.stubGlobal("fetch", upstream);
    const env = await withState("convex");
    expect(await (await idea(env, IVY, "mutation", "ideas:commit", { ideaId: "i1-convex", workspace: "interrogation", baseRev: 0, body: {}, summary: {}, by: "x" })).json()).toEqual({ status: "success", value: { rev: 1 } });
    // The relay first asks Convex whose idea it is, then commits.
    expect(upstream).toHaveBeenCalledTimes(2);
    expect(await logged("ideas")).toEqual([]);
  });

  it("while frozen, tells every write the cloud is moving and still reads from Convex", async () => {
    const upstream = vi.fn(async () => Response.json({ status: "success", value: [] }));
    vi.stubGlobal("fetch", upstream);
    const env = await withState("frozen");
    for (const answer of [
      await idea(env, IVY, "mutation", "ideas:commit", { ideaId: "i1-frozen", workspace: "interrogation", baseRev: 0, body: {}, summary: {} }),
      await idea(env, IVY, "mutation", "thumbnails:putAsset", { assetId: "a1-frozen", body: {} }),
      await script(env, WRITER, "mutation", "writer:commitScript", { scriptId: "s1", baseRev: 0, title: "t", bodyKey: "writer/scripts/s1/s.json", bodySize: 1, files: [], summary: { kind: "interrogation" }, holder: "mac" }),
    ]) {
      expect(answer.status).toBe(503);
      expect(await answer.json()).toEqual({ error: PAUSED_MESSAGE });
    }
    expect(upstream).not.toHaveBeenCalled();
    expect(await (await idea(env, IVY, "query", "ideas:list")).json()).toEqual({ status: "success", value: [] });
    expect(await (await script(env, WRITER, "query", "writer:listScripts")).json()).toEqual({ status: "success", value: [] });
    expect(upstream).toHaveBeenCalledTimes(2);
  });

  it("on d1, answers ideas and thumbnails from their ports, refusals as Convex's, each write in the change log, never calling Convex", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const env = await withState("d1");
    const made = await (await idea(env, IVY, "mutation", "ideas:commit", { ideaId: "i1-d1", workspace: "interrogation", baseRev: 0, body: { titles: ["One"] }, summary: { title: "One" }, by: "sent by the Mac", actor: { sub: "someone-else", name: "Forged" } })).json();
    expect(made).toEqual({ status: "success", value: { rev: 1 } });
    // Who changed it and who started it come from the token, never the caller.
    const got = (await (await idea(env, IVY, "query", "ideas:get", { ideaId: "i1-d1" })).json()) as { value: Record<string, unknown> };
    expect(got.value).toMatchObject({ ideaId: "i1-d1", rev: 1, body: { titles: ["One"] }, updatedBy: "person-i", createdBy: { sub: "person-i", name: "person-i", picture: null } });
    // The same save again (a lost response): a conflict at the rev it made, which Edit reads and merges on.
    expect(await (await idea(env, IVY, "mutation", "ideas:commit", { ideaId: "i1-d1", workspace: "interrogation", baseRev: 0, body: {}, summary: {} })).json()).toMatchObject({ status: "error", errorData: { code: "conflict", rev: 1 } });
    // Another workspace's: refused by the relay before the port, and by the port for a read.
    expect((await idea(env, BO, "mutation", "ideas:remove", { ideaId: "i1-d1" })).status).toBe(403);
    expect((await idea(env, BO, "query", "ideas:get", { ideaId: "i1-d1" })).status).toBe(403);
    expect(await (await idea(env, BO, "query", "ideas:list")).json()).toEqual({ status: "success", value: [] });
    expect(await (await idea(env, IVY, "mutation", "ideas:remove", { ideaId: "i1-d1" })).json()).toEqual({ status: "success", value: { deleted: true } });
    expect(await (await idea(env, IVY, "mutation", "thumbnails:commit", { thumbId: "t1-d1", baseRev: 0, body: {}, summary: {} })).json()).toEqual({ status: "success", value: { rev: 1 } });
    expect(await (await idea(env, IVY, "mutation", "thumbnails:putAsset", { assetId: "a1-d1", body: { name: "Arrow" } })).json()).toEqual({ status: "success", value: { ok: true } });
    expect(await (await idea(env, IVY, "query", "thumbnails:get", { thumbId: "t1-d1", extra: 1 })).json()).toMatchObject({ status: "error", errorMessage: expect.stringMatching(/^ArgumentValidationError/) });
    expect(upstream).not.toHaveBeenCalled();
    expect((await logged("ideas")).map((one) => one.op)).toEqual(["insert", "update"]);
    expect(JSON.parse((await logged("ideas"))[1].row!)).toMatchObject({ ideaId: "i1-d1", rev: 2, deletedAt: expect.any(Number) });
    expect((await logged("thumbnails")).map((one) => one.op)).toEqual(["insert"]);
    expect((await logged("thumbnailAssets")).map((one) => one.op)).toEqual(["insert"]);
  });

  it("on d1, answers Script mode's scripts from their ports (and Edit's handoff reads), the relay's checks reading D1", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const env = await withState("d1");
    const commit = (baseRev: number, name: string) => ({ scriptId: "s1-d1", baseRev, title: "One", bodyKey: `writer/scripts/s1-d1/${name}.json`, bodySize: 10, files: [{ name: "a.mp4", key: "writer/scripts/s1-d1/a.mp4", size: 5 }], summary: { kind: "interrogation" }, holder: "mac-w" });
    expect(await (await script(env, WRITER, "mutation", "writer:commitScript", commit(0, "one"))).json()).toEqual({ status: "success", value: { rev: 1, stale: [] } });
    expect(await (await script(env, WRITER, "mutation", "writer:commitScript", commit(1, "two"))).json()).toEqual({ status: "success", value: { rev: 2, stale: ["writer/scripts/s1-d1/one.json"] } });
    expect(await (await script(env, WRITER, "mutation", "writer:commitScript", commit(1, "three"))).json()).toMatchObject({ status: "error", errorData: { code: "conflict", rev: 2 } });
    const changes = (await (await script(env, WRITER, "query", "writer:scriptChanges", { since: Date.now() - 1000 })).json()) as { value: { full: boolean; scripts: { scriptId: string }[] } };
    expect(changes.value.full).toBe(false);
    expect(changes.value.scripts.map((one) => one.scriptId)).toEqual(["s1-d1"]);
    // Edit's handoff read through the generic route, on D1 too.
    const listed = (await (await post(env, "/v1/cloud/convex", WRITER, "query", "writer:listScripts")).json()) as { value: { scriptId: string; rev: number }[] };
    expect(listed.value).toEqual([expect.objectContaining({ scriptId: "s1-d1", rev: 2 })]);
    // Another kind's writer: the relay reads the script's summary from D1 and refuses, before and through the port.
    expect((await script(env, FOIA, "query", "writer:getScript", { scriptId: "s1-d1" })).status).toBe(403);
    expect((await script(env, FOIA, "mutation", "writer:commitScript", { ...commit(2, "four"), summary: { kind: "foia" } })).status).toBe(403);
    expect((await script(env, FOIA, "mutation", "writer:deleteScript", { scriptId: "s1-d1", holder: "mac-f" })).status).toBe(403);
    expect(await (await script(env, WRITER, "mutation", "writer:deleteScript", { scriptId: "s1-d1", holder: "mac-w" })).json()).toEqual({ status: "success", value: { deleted: true, keys: ["writer/scripts/s1-d1/two.json", "writer/scripts/s1-d1/a.mp4"] } });
    expect(await (await script(env, WRITER, "query", "writer:getScript", { scriptId: "s1-d1" })).json()).toMatchObject({ status: "success", value: { scriptId: "s1-d1", rev: 3, files: [], deletedAt: expect.any(Number) } });
    expect(upstream).not.toHaveBeenCalled();
    expect((await logged("writerScripts")).map((one) => one.op)).toEqual(["insert", "update", "update"]);
  });

  // Dec 6 (B5): the handoff's list was the whole list every minute; now what changed, through Edit's own route.
  it("on d1, Edit's route answers the handoff's scriptChanges, only what the caller may see, naming a changed one they may not as gone", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const env = await withState("d1");
    const since = Date.now() - 1000;
    const made = { scriptId: "s2-handoff", baseRev: 0, title: "Two", bodyKey: "writer/scripts/s2-handoff/one.json", bodySize: 10, files: [], summary: { kind: "interrogation" }, holder: "mac-w" };
    expect(await (await script(env, WRITER, "mutation", "writer:commitScript", made)).json()).toEqual({ status: "success", value: { rev: 1, stale: [] } });
    type Changes = { status: string; value: { full: boolean; scripts: { scriptId: string }[]; gone?: string[] } };
    const changes = async (token: string, args: Record<string, unknown>) => (await (await post(env, "/v1/cloud/convex", token, "query", "writer:scriptChanges", args)).json()) as Changes;
    // Who may read it: the change, and nothing gone.
    const theirs = await changes(WRITER, { since });
    expect(theirs.value.full).toBe(false);
    expect(theirs.value.scripts.map((one) => one.scriptId)).toContain("s2-handoff");
    expect(theirs.value.gone).toBeUndefined();
    // Who may not (another kind's writer), even claiming to be an admin: not the row, only its id as gone.
    const other = await changes(FOIA, { since, caller: { sub: "x", admin: true, perms: [] } });
    expect(other.value.scripts.map((one) => one.scriptId)).not.toContain("s2-handoff");
    expect(other.value.gone).toContain("s2-handoff");
    // The whole list (no cursor) names nothing gone: the handoff starts again from it.
    const whole = await changes(FOIA, {});
    expect(whole.value.full).toBe(true);
    expect(whole.value.scripts).toEqual([]);
    expect(whole.value.gone).toBeUndefined();
    expect(upstream).not.toHaveBeenCalled();
  });

  it("on d1, a D1 that fails is a 502 Edit asks again on, as a Convex that couldn't be reached", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    vi.spyOn(console, "error").mockImplementation(() => {});
    const down = { prepare: () => { throw new Error("D1 is unreachable"); }, batch: async () => { throw new Error("D1 is unreachable"); } };
    const env = { ...(await withState("d1")), DB: down } as unknown as Env;
    for (const answer of [
      await idea(env, IVY, "query", "ideas:list"),
      await idea(env, IVY, "mutation", "thumbnails:putAsset", { assetId: "a1-down", body: {} }),
      await script(env, WRITER, "query", "writer:listScripts"),
      await post(env, "/v1/cloud/convex", WRITER, "query", "writer:listScripts"),
    ]) {
      expect(answer.status).toBe(502);
      expect(await answer.json()).toEqual({ error: "D1: D1 is unreachable" });
    }
    expect(upstream).not.toHaveBeenCalled();
  });

  it("two saves racing from one revision: one lands, the other is a conflict, never a lost update", async () => {
    const ctx: PortCtx = { db: d1.db, now: Date.now, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "" };
    const caller = { sub: "person-i", admin: false, perms: ["ideas.interrogation"] };
    const save = (text: string, baseRev: number) => answerOf("ideas:commit", "mutation", ctx, { ideaId: "i-race", workspace: "interrogation", baseRev, body: { text }, summary: {}, by: text, caller });
    const first = await Promise.all([save("a", 0), save("b", 0)]);
    expect(first.filter((one) => one.status === "success")).toEqual([{ status: "success", value: { rev: 1 } }]);
    expect(first.filter((one) => one.status === "error")).toEqual([expect.objectContaining({ errorData: expect.objectContaining({ code: "conflict", rev: 1 }) })]);
    const second = await Promise.all([save("c", 1), save("d", 1), save("e", 1)]);
    expect(second.filter((one) => one.status === "success")).toHaveLength(1);
    expect(second.filter((one) => one.status === "error").map((one) => (one.errorData as { code: string }).code)).toEqual(["conflict", "conflict"]);
    const rows = (await d1.db.prepare('SELECT "rev", "updatedBy" FROM "ideas" WHERE "ideaId" = ?').bind("i-race").all<{ rev: number; updatedBy: string }>()).results;
    expect(rows).toHaveLength(1);
    expect(rows[0].rev).toBe(2);
    // Two changes logged: what landed, nothing that lost.
    expect((await d1.db.prepare('SELECT count(*) AS n FROM "_changes" WHERE "tbl" = \'ideas\' AND json_extract("row", \'$.ideaId\') = \'i-race\'').first<{ n: number }>())?.n).toBe(2);
    // A command asked for twice at once is made once; claimed twice at once, claimed once.
    const operator = { sub: "op", admin: true };
    const owner = { sub: "owner", admin: false };
    expect((await answerOf("writerSupport:register", "mutation", ctx, { actor: owner, deviceId: "mac-r", label: "Mac", build: "1" })).status).toBe("success");
    const asked = await Promise.all([1, 2].map(() => answerOf("writerSupport:requestAction", "mutation", ctx, { actor: operator, deviceId: "mac-r", commandId: "cmd-r", kind: "diagnostics" })));
    expect(asked.map((one) => one.status).sort()).toEqual(["error", "success"]);
    const claims = await Promise.all([1, 2].map(() => answerOf("writerSupport:claim", "mutation", ctx, { actor: owner, deviceId: "mac-r", commandId: "cmd-r" })));
    expect(claims.map((one) => one.value).sort()).toEqual([false, true]);
  });
});
