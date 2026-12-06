// writer_handoff.ts's list kept from what changed (`writer:scriptChanges` through Edit's route, Dec 6): a new
// script, an edited one, a deleted one and one the person loses access to all reach Home's list through the delta,
// in the order the whole list gave; an older relay that refuses the call gets the whole list, as before.

import { afterAll, afterEach, beforeAll, beforeEach, expect, test } from "bun:test";

import * as accounts from "../src/accounts.ts";
import { handoffPullsForTests, list, resetHandoffForTests } from "../src/writer_handoff.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

/** The cloud's rows, when each last changed, and the channels the relay hides from this person (its readable()). */
const rows = new Map<string, Record<string, unknown>>();
const changedAt = new Map<string, number>();
let clock = 0;
let hidden = new Set<string>();
/** An older relay: refuses `scriptChanges` on Edit's route, as it did before Dec 6. */
let older = false;
const asked: { path: string; since?: number }[] = [];

const seen = (row: Record<string, unknown>) => !hidden.has(String((row.summary as { channel?: string }).channel ?? ""));
const put = (scriptId: string, fields: Record<string, unknown>) => {
  clock += 1;
  rows.set(scriptId, { scriptId, title: scriptId, rev: 1, summary: { kind: "foia" }, deletedAt: null, ...rows.get(scriptId), updatedAt: clock, ...fields });
  changedAt.set(scriptId, clock);
};

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  mock.on("POST", "/v1/cloud/convex", (request) => {
    const { path, args } = request.json<{ path: string; args: { since?: number } }>();
    asked.push({ path, ...(args.since === undefined ? {} : { since: args.since }) });
    // The whole list, newest first, as listScripts gives it (the relay leaves out what the person may not see).
    const all = () => [...rows.values()].sort((a, b) => Number(b.updatedAt) - Number(a.updatedAt));
    if (path === "writer:listScripts") return Response.json({ status: "success", value: all().filter(seen) });
    if (path === "writer:scriptChanges") {
      if (older) return Response.json({ error: "Only the edit: and reviews: functions Edit calls, and Writer's script reads, can be called." }, { status: 403 });
      if (args.since === undefined) return Response.json({ status: "success", value: { full: true, cursor: clock, scripts: all().filter(seen) } });
      const changed = all().filter((row) => (changedAt.get(String(row.scriptId)) ?? 0) > args.since!);
      const gone = changed.filter((row) => !seen(row)).map((row) => String(row.scriptId));
      return Response.json({ status: "success", value: { full: false, cursor: clock, scripts: changed.filter(seen), ...(gone.length > 0 ? { gone } : {}) } });
    }
    return Response.json({ status: "error", errorData: { message: `no ${path}` } });
  });
});

afterAll(() => {
  restore();
  mock.stop();
});

// Another file's list may have run first in this process (an answer this one's isn't): each test starts fresh.
beforeEach(() => resetHandoffForTests());

afterEach(() => {
  rows.clear();
  changedAt.clear();
  hidden = new Set();
  older = false;
  asked.length = 0;
  resetHandoffForTests();
  accounts.resetForTests();
});

test("a new, an edited, a deleted script and one the person loses access to reach the list through the delta, in the whole list's order", async () => {
  const { app, cleanup } = fixtureHome("handoff-delta");
  try {
    accounts.signedInForTests(["use", "edit.bodycam", "channel.inspector"]);
    put("old", {});
    put("edited", {});
    put("deleted", {});
    put("moved", { summary: { kind: "foia", channel: "inspector" } });
    put("sent", { handoff: { at: clock + 100, by: "Mathias", rev: 1 } });
    const ids = async () => (await list(app)).map((one) => one.id);
    expect(await ids()).toEqual(["sent", "moved", "deleted", "edited", "old"]);

    put("new", {});
    put("edited", { title: "Edited", rev: 2 });
    // Deleted on another Mac: its tombstone.
    put("deleted", { deletedAt: clock + 1, rev: 2 });
    // Moved to a channel this person wasn't given: the relay names it gone.
    hidden = new Set(["other"]);
    put("moved", { summary: { kind: "foia", channel: "other" } });
    const delta = await list(app);
    expect(delta.map((one) => one.id)).toEqual(["sent", "edited", "new", "old"]);
    expect(delta.find((one) => one.id === "edited")?.title).toBe("Edited");
    // The same list the whole list gives, in the same order.
    resetHandoffForTests();
    older = true;
    expect(await list(app)).toEqual(delta);
    expect(handoffPullsForTests).toEqual(["list"]);

    // Every pull through the delta asked only from its cursor; nothing else.
    expect(asked.slice(0, 2)).toEqual([{ path: "writer:scriptChanges" }, { path: "writer:scriptChanges", since: 5 }]);
  } finally {
    cleanup();
  }
});

test("a grant taken back starts the list again from the whole of it; nothing changed asks for nothing", async () => {
  const { app, cleanup } = fixtureHome("handoff-grants");
  try {
    accounts.signedInForTests(["use", "edit.bodycam", "channel.inspector"]);
    put("v1", {});
    put("inspector", { summary: { kind: "foia", channel: "inspector" } });
    expect((await list(app)).map((one) => one.id)).toEqual(["inspector", "v1"]);
    expect((await list(app)).map((one) => one.id)).toEqual(["inspector", "v1"]);
    // The channel taken back at accounts: the relay hides its scripts, though none of them changed.
    hidden = new Set(["inspector"]);
    accounts.signedInForTests(["use", "edit.bodycam"]);
    expect((await list(app)).map((one) => one.id)).toEqual(["v1"]);
    expect(handoffPullsForTests).toEqual(["full", "changes", "full"]);
    expect(asked.every((one) => one.path === "writer:scriptChanges")).toBe(true);
  } finally {
    cleanup();
  }
});

test("an older relay that refuses scriptChanges on Edit's route gets the whole list, and isn't asked it again every minute", async () => {
  const { app, cleanup } = fixtureHome("handoff-older");
  try {
    older = true;
    put("one", {});
    put("two", {});
    expect((await list(app)).map((one) => one.id)).toEqual(["two", "one"]);
    expect((await list(app)).map((one) => one.id)).toEqual(["two", "one"]);
    expect(handoffPullsForTests).toEqual(["list", "list"]);
    expect(asked.map((one) => one.path)).toEqual(["writer:scriptChanges", "writer:listScripts", "writer:listScripts"]);
  } finally {
    cleanup();
  }
});
