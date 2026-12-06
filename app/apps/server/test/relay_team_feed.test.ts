// The relay's half of the team's feed (apps/relay/src/db/topics.ts, changes.ts, machines.ts): a write on D1 names the
// topics of the tables it changed, once it committed, and `Machines` tells each socket only what's theirs.

import { afterAll, beforeAll, expect, test } from "bun:test";

import { tellChanged } from "../../relay/src/changes.ts";
import { local, type Local } from "../../relay/src/db/local.ts";
import { tableNumber } from "../../relay/src/db/port-kit.ts";
import { answerOf } from "../../relay/src/db/ports.ts";
import { livePortCtx } from "../../relay/src/db/port-kit.ts";
import { noticesOf, recording, writtenTable } from "../../relay/src/db/topics.ts";
import { Hub } from "../../relay/src/machines.ts";

let d1: Local;

beforeAll(async () => {
  d1 = await local();
  await d1.db.batch(["editLater", "editSeen", "editProjects"].map((name, i) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, 10_001 + i)));
});

afterAll(async () => {
  await d1.dispose();
});

const caller = (sub: string) => ({ sub, admin: true, perms: [] as string[] });

test("a write statement's table is read from its SQL; a read has none", () => {
  expect(writtenTable('INSERT INTO "editLater" ("_id") VALUES (?)')).toBe("editLater");
  expect(writtenTable('  UPDATE "reviews" SET "x" = ? WHERE "_id" = ?')).toBe("reviews");
  expect(writtenTable('DELETE FROM "editSeen" WHERE "_id" IN (?, ?)')).toBe("editSeen");
  expect(writtenTable("INSERT OR IGNORE INTO ideas (x) VALUES (1)")).toBe("ideas");
  expect(writtenTable('SELECT * FROM "editLater"')).toBeNull();
  expect(writtenTable('SELECT abs(CASE WHEN EXISTS (SELECT 1 FROM "_changes") THEN 1 ELSE 0 END)')).toBeNull();
});

test("a port's write names its topic once it committed; a refusal or a read names none", async () => {
  const ctx = livePortCtx(d1.db, "");
  const set = await answerOf("edit:setLater", "mutation", ctx, { key: "edit:p1", caller: caller("a") });
  expect(set.status).toBe("success");
  expect([...ctx.notices]).toEqual(["changed:later"]);

  const refused = livePortCtx(d1.db, "");
  expect((await answerOf("edit:setLater", "mutation", refused, { key: "nope", caller: caller("a") })).status).toBe("error");
  expect([...refused.notices]).toEqual([]);

  const read = livePortCtx(d1.db, "");
  expect((await answerOf("edit:listLater", "query", read, { caller: caller("a") })).status).toBe("success");
  expect([...read.notices]).toEqual([]);

  // Clearing a key that isn't there changes no row: nothing to tell.
  const nothing = livePortCtx(d1.db, "");
  expect((await answerOf("edit:clearLater", "mutation", nothing, { key: "edit:none", caller: caller("a") })).status).toBe("success");
  expect([...nothing.notices]).toEqual([]);
  const cleared = livePortCtx(d1.db, "");
  expect((await answerOf("edit:clearLater", "mutation", cleared, { key: "edit:p1", caller: caller("a") })).status).toBe("success");
  expect([...cleared.notices]).toEqual(["changed:later"]);
});

test("one person's topic is named with whose it is", async () => {
  const ctx = livePortCtx(d1.db, "");
  expect((await answerOf("edit:markSeen", "mutation", ctx, { key: "edit:p1", at: 1_000, caller: caller("person-a") })).status).toBe("success");
  expect([...ctx.notices]).toEqual(["changed:seen@person-a"]);
  // Without a caller (the relay's own work) it has no one to reach.
  expect(noticesOf(["editSeen", "editLater", "_changes", "cleanup"], undefined)).toEqual(["changed:later"]);
});

test("a batch that fails notes nothing; the database's per-database cache is shared through the wrapper", async () => {
  const written = new Set<string>();
  const db = recording(d1.db, written);
  await expect(db.batch([db.prepare('INSERT INTO "editLater" ("_id") VALUES (?)').bind("x")])).rejects.toThrow();
  expect([...written]).toEqual([]);
  expect(db.base).toBe(d1.db);
  expect(await tableNumber(db, "editLater")).toBe(10_001);
});

test("Machines tells each connection its topics in one frame; one person's only to them; hello says it sends them", () => {
  const hub = new Hub({ session: () => ({ watch: () => () => {}, healthy: () => true, renewed: () => {}, close: () => {} }), verify: async () => "a" });
  const heard: Record<string, unknown[]> = { a: [], b: [], old: [] };
  const socket = (who: string) => ({ send: (text: string) => heard[who]!.push(JSON.parse(text)), close: () => {} });
  hub.open(socket("a"), "person-a", "t", true);
  hub.open(socket("b"), "person-b", "t", true);
  hub.open(socket("old"), "person-c", "t");
  expect(heard.a).toEqual([{ t: "hello", feed: true }]);
  expect(heard.old).toEqual([]);
  expect(hub.changed(["later", "seen@person-a"])).toBe(3);
  expect(heard.a!.at(-1)).toEqual({ t: "changed", topics: ["later", "seen"] });
  expect(heard.b!.at(-1)).toEqual({ t: "changed", topics: ["later"] });
  expect(hub.changed(["seen@person-b"])).toBe(1);
  expect(heard.a!.at(-1)).toEqual({ t: "changed", topics: ["later", "seen"] });
  expect(heard.b!.at(-1)).toEqual({ t: "changed", topics: ["seen"] });
});

test("tellChanged makes one call to Machines for every topic, and none when nothing changed", async () => {
  const calls: { url: string; body: string; backend: string | null }[] = [];
  const namespace = { idFromName: (name: string) => name, get: () => ({ fetch: async (request: Request) => (calls.push({ url: request.url, body: await request.text(), backend: request.headers.get("x-edit-backend") }), new Response("{}")) }) };
  await tellChanged({ MACHINES: namespace }, new Set(["changed:later", "changed:reviews", "review:abc", "changed:seen@a"]));
  // Says the store is D1: a Machines from before the feed takes it for one of its own requests, and must not read Convex.
  expect(calls).toEqual([{ url: "https://machines/changed", body: JSON.stringify({ topics: ["later", "reviews", "seen@a"] }), backend: "d1" }]);
  await tellChanged({ MACHINES: namespace }, new Set());
  await tellChanged({ MACHINES: namespace }, new Set(["review:abc"]));
  expect(calls.length).toBe(1);
  // A Machines that fails never fails the write.
  await tellChanged({ MACHINES: { idFromName: () => "", get: () => ({ fetch: async () => Promise.reject(new Error("down")) }) } }, new Set(["changed:later"]));
});
