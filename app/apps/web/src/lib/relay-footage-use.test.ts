import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { forgetProjects } from "../../../relay/src/cloud";
import { dueNote, forgetNoted, idleFootage, NOTE_EVERY_MS, useRoute as footageUseRoute, type Lister, type UseStorage } from "../../../relay/src/footage_use";
import relay, { type Env } from "../../../relay/src/index";

const DAY = 86_400_000;

/** The Durable Object's storage, in memory. */
function memory(): UseStorage & { values: Map<string, unknown> } {
  const values = new Map<string, unknown>();
  return {
    values,
    get: async <T>(key: string) => values.get(key) as T | undefined,
    put: async (key: string, value: unknown) => void values.set(key, value),
    list: async <T>({ prefix, startAfter, limit }: { prefix: string; startAfter?: string; limit: number }) =>
      new Map([...values].filter(([key]) => key.startsWith(prefix) && (startAfter === undefined || key > startAfter)).sort(([a], [b]) => (a < b ? -1 : 1)).slice(0, limit)) as Map<string, T>,
  };
}

/** The BUDGET binding with its "footage-used" instance over `storage` (as index.ts's TranscriptionBudget routes it). */
function budget(storage: UseStorage, now: () => number) {
  return { idFromName: (name: string) => name, get: () => ({ fetch: (request: Request) => footageUseRoute(request, storage, now()) }) };
}

let ADMIN = "";
let PERSON = "";
beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  const sign = (claims: Record<string, unknown>, sub: string) => new SignJWT(claims).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject(sub).setIssuedAt().setExpirationTime("1h").sign(privateKey);
  ADMIN = await sign({ perms: ["use"], admin: true }, "person-a");
  PERSON = await sign({ perms: ["use", "edit.bodycam"], admin: false }, "person-t");
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
});
beforeEach(() => {
  forgetNoted();
  forgetProjects();
});

describe("footage's last reads on R2 (footage_use.ts)", () => {
  it("notes a footage key at most once an hour per copy of the relay, never anything else", () => {
    expect(dueNote("edit/originals/drive/abc/a.mp4", 0)).toBe(true);
    expect(dueNote("edit/originals/drive/abc/a.mp4", NOTE_EVERY_MS - 1)).toBe(false);
    expect(dueNote("edit/originals/drive/abc/a.mp4", NOTE_EVERY_MS)).toBe(true);
    expect(dueNote("edit/exports/p1/final.mp4", 0)).toBe(false);
    expect(dueNote("edit/projects/p1/project.json", 0)).toBe(false);
  });

  it("keeps each key's latest read and when counting began; reads page through in order", async () => {
    const storage = memory();
    const post = (path: string, body: unknown, now: number) => footageUseRoute(new Request(`https://budget${path}`, { method: "POST", body: JSON.stringify(body) }), storage, now);
    await post("/footage/used", { keys: ["edit/proxies/drive/b.mp4", "edit/exports/x.mp4"], at: 50 }, 100);
    await post("/footage/used", { keys: ["edit/proxies/drive/b.mp4"], at: 20 }, 200);
    expect(storage.values.get("used:edit/proxies/drive/b.mp4")).toBe(50);
    expect(storage.values.has("used:edit/exports/x.mp4")).toBe(false);
    expect(storage.values.get("since")).toBe(100);
    const page = (await (await post("/footage/list", {}, 300)).json()) as { reads: [string, number][]; next: string | null; since: number };
    expect(page).toEqual({ reads: [["edit/proxies/drive/b.mp4", 50]], next: null, since: 100 });
  });

  it("reports what a sweep would delete: footage unread 14 days, a key never seen read counting from when counting began", async () => {
    const storage = memory();
    const now = 1_000 * DAY;
    const env = { BUDGET: budget(storage, () => now) };
    // Counting began 20 days ago; one proxy read 15 days ago, one 2 days ago; one original never seen read.
    storage.values.set("since", now - 20 * DAY);
    storage.values.set("used:edit/proxies/drive/old.mp4", now - 15 * DAY);
    storage.values.set("used:edit/proxies/drive/new.mp4", now - 2 * DAY);
    const objects: Record<string, { key: string; size: number }[]> = {
      "edit/originals/": [{ key: "edit/originals/drive/never/a.mp4", size: 5000 }],
      "edit/proxies/": [{ key: "edit/proxies/drive/old.mp4", size: 300 }, { key: "edit/proxies/drive/new.mp4", size: 200 }],
    };
    // Two pages for the proxies, to follow the cursor.
    const list: Lister = async (prefix, cursor) => {
      const all = objects[prefix] ?? [];
      return cursor === undefined && all.length > 1 ? { objects: all.slice(0, 1), cursor: "2" } : { objects: cursor === "2" ? all.slice(1) : all };
    };
    const report = await idleFootage(env, list, now);
    expect(report).toMatchObject({ idleDays: 14, trackingSince: now - 20 * DAY, objects: 3, count: 2, bytes: 5300 });
    expect(report.byPrefix["edit/originals/"]).toEqual({ count: 1, bytes: 5000 });
    expect(report.biggest).toEqual([
      { key: "edit/originals/drive/never/a.mp4", bytes: 5000, lastUsed: null },
      { key: "edit/proxies/drive/old.mp4", bytes: 300, lastUsed: now - 15 * DAY },
    ]);
    // Counting begun 5 days ago: nothing never seen read is idle yet.
    storage.values.set("since", now - 5 * DAY);
    expect((await idleFootage(env, list, now)).count).toBe(1);
  });

  it("a GET handed out for footage is noted after the answer; the report is an admin's alone", async () => {
    const storage = memory();
    const env = {
      R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "AKID", R2_SECRET_ACCESS_KEY: "SECRET", R2_BUCKET: "bucket",
      BUDGET: budget(storage, () => Date.now()),
    } as unknown as Env;
    const later: Promise<unknown>[] = [];
    const ctx = { waitUntil: (promise: Promise<unknown>) => void later.push(promise) };
    const call = (route: string, body: unknown, token: string) =>
      relay.fetch(new Request(`https://relay.test/v1/cloud/${route}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify(body) }), env, ctx);
    expect((await call("r2/url", { key: "edit/originals/drive/abc/a.mp4", method: "GET" }, PERSON)).status).toBe(200);
    expect((await call("r2/url", { key: "edit/originals/drive/abc/a.mp4", method: "HEAD" }, PERSON)).status).toBe(200);
    expect((await call("r2/url", { key: "edit/originals/drive/xyz/b.mp4", method: "HEAD" }, PERSON)).status).toBe(200);
    await Promise.all(later);
    expect([...storage.values.keys()].filter((key) => key.startsWith("used:"))).toEqual(["used:edit/originals/drive/abc/a.mp4"]);
    expect((await call("r2/idle", {}, PERSON)).status).toBe(403);
    vi.stubGlobal("fetch", async () => new Response("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"));
    try {
      const answer = await call("r2/idle", { fresh: true }, ADMIN);
      expect(answer.status).toBe(200);
      expect(await answer.json()).toMatchObject({ objects: 0, count: 0 });
      // Kept: the next ask without `fresh` reads it back.
      expect(storage.values.get("report")).toMatchObject({ objects: 0 });
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
