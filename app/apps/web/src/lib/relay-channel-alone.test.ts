// A channel given is all a person needs to work on that channel (Sphe, Nov 21:
// "a channel I've given a person access to should be all they need"), on the
// relay as in Edit (apps/server/src/kinds.ts, script/can.ts, ideas/routes.ts):
// its edits, scripts, ideas and thumbnails by the channel alone, in full or by
// its label; work of no channel by its kind, as before; a channel's own files
// by their own rule. Against a stand-in Convex.

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { mayVoice, readCutOffsWith, useKeys, type Caller } from "../../../relay/src/auth";
import { channelRefused, ideaRefused } from "../../../relay/src/authz";
import { PROJECT_TYPES } from "../../../relay/src/db/channel-grants";
import { mayIdeaOf, mayReadScript, mayWork, shapeOf } from "../../../relay/src/db/access";
import { forgetProjects } from "../../../relay/src/cloud";
import { bodyKey } from "../../../relay/src/db/bodies";
import { stringify } from "../../../relay/src/db/cjson";
import type { D1 } from "../../../relay/src/db/d1";
import { encode } from "../../../relay/src/db/ids";
import { local, type Local } from "../../../relay/src/db/local";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";
import { mayIdeas } from "../../../relay/src/ideas";
import relay, { type Env } from "../../../relay/src/index";
import { forgetScripts } from "../../../relay/src/script_cloud";
import { SCRIPT_KEYS, SCRIPTS_TABLE } from "../../../relay/src/script_names";

const X = "inspectorted1";
const Y = "drinsanity";
const tokens: Record<string, string> = {};
/** Who's asking: only channel x, only its label, only a kind (each of edits, scripts, ideas), both, an admin. */
const PEOPLE: Record<string, { perms: string[]; admin?: boolean }> = {
  mixed: { perms: ["use", `channel.${X}.label`, `channel.${Y}`, `own.${X}.edit`, `own.${X}.thumbnail`, `own.${Y}.script`, `own.${Y}.idea`] },
  limited: { perms: ["use", `channel.${X}`, ...PROJECT_TYPES.map((type) => `own.${X}.${type}`)] },
  channel: { perms: ["use", `channel.${X}`] },
  label: { perms: ["use", `channel.${X}.label`] },
  editor: { perms: ["use", "edit.bodycam"] },
  scripter: { perms: ["use", "scripts.interrogation"] },
  ideas: { perms: ["use", "ideas.interrogation"] },
  subtitler: { perms: ["use", "video.subtitles"] },
  admin: { perms: ["use"], admin: true },
};

const NUMBERS = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
let d1: Local;

beforeAll(async () => {
  d1 = await local();
  await d1.db.batch([...NUMBERS].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  for (const [name, claims] of Object.entries(PEOPLE)) {
    tokens[name] = await new SignJWT({ perms: claims.perms, admin: claims.admin === true, name })
      .setProtectedHeader({ alg: "RS256", kid: "t1" })
      .setIssuer("https://accounts.spheceo.com")
      .setAudience("edit")
      .setSubject(`person-${name}`)
      .setIssuedAt()
      .setExpirationTime("1h")
      .sign(privateKey);
  }
  vi.spyOn(console, "log").mockImplementation(() => {});
}, 60_000);
afterAll(async () => {
  useKeys(null);
  readCutOffsWith(null);
  await d1?.dispose();
});
afterEach(() => {
  vi.unstubAllGlobals();
  forgetProjects();
  forgetScripts();
});

const envOf = (): Env => ({
  R2_ACCOUNT_ID: "account",
  R2_ACCESS_KEY_ID: "AKID",
  R2_SECRET_ACCESS_KEY: "SECRET",
  R2_BUCKET: "bucket",
  DB: d1.db,
  STAMP_CREATOR: "1",
}) as Env;

async function put(db: D1, table: string, fields: Record<string, unknown>): Promise<string> {
  const id = encode(NUMBERS.get(table)!, crypto.getRandomValues(new Uint8Array(16)));
  const { row, problems } = rowOf(table, stringify({ _id: id, _creationTime: 1_800_000_000_000, ...fields }));
  if (problems.length > 0) throw new Error(`${table}: ${problems.join(", ")}`);
  const { sql, values } = insertOf(table, { ...row, ...(table === "_storage" ? { key: bodyKey(id) } : {}) });
  await db.prepare(sql).bind(...values).run();
  return id;
}

/** Seed D1 with these projects, scripts and ideas (clearing prior test rows). */
async function seedD1(rows: { projects?: Record<string, Record<string, unknown>>; scripts?: Record<string, Record<string, unknown>>; ideas?: Record<string, Record<string, unknown>> }) {
  await d1.db.batch([
    d1.db.prepare('DELETE FROM "editProjects"'),
    d1.db.prepare(`DELETE FROM "${SCRIPTS_TABLE}"`),
    d1.db.prepare('DELETE FROM "ideas"'),
    d1.db.prepare('DELETE FROM "thumbnails"'),
    d1.db.prepare('DELETE FROM "editLocks"'),
    d1.db.prepare('DELETE FROM "editLater"'),
    d1.db.prepare('DELETE FROM "reviews"'),
  ]);
  for (const p of Object.values(rows.projects ?? {})) {
    const body = await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: `u-${String(p.projectId)}` });
    await put(d1.db, "editProjects", { name: String(p.projectId), rev: 1, body, bodySize: 2, updatedAt: 1, updatedBy: "s", ...p });
  }
  for (const s of Object.values(rows.scripts ?? {})) {
    await put(d1.db, SCRIPTS_TABLE, { title: String(s.scriptId), rev: 1, bodyKey: `${SCRIPT_KEYS}scripts/${String(s.scriptId)}/body/1-ff.json`, bodySize: 2, files: [], updatedAt: 1, updatedBy: "s", ...s });
  }
  for (const idea of Object.values(rows.ideas ?? {})) {
    await put(d1.db, "ideas", { rev: 1, body: {}, updatedAt: 1, updatedBy: "s", ...idea });
  }
  vi.stubGlobal("fetch", async (url: string) => {
    if (String(url).includes("cloudflarestorage.com")) return new Response(null, { status: 204 });
    return new Response("unexpected fetch", { status: 599 });
  });
}

const post = (path: string, body: unknown, who: string) =>
  relay.fetch(new Request(`https://relay.test${path}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${tokens[who]}` }, body: JSON.stringify(body) }), envOf());
const get = (path: string, who: string) => relay.fetch(new Request(`https://relay.test${path}`, { headers: { authorization: `Bearer ${tokens[who]}` } }), envOf());
const edit = (path: string, args: Record<string, unknown>, who: string) => post("/v1/cloud/convex", { kind: path === "edit:commitProject" ? "mutation" : "query", path, args }, who);
const scriptCall = (route: string, body: unknown, who: string) => post(`/v1/cloud/scripts/${route}`, body, who);
const ideas = (path: string, kind: string, args: Record<string, unknown>, who: string) => post("/v1/ideas/convex", { kind, path, args }, who);
const person = (perms: string[], admin = false): Extract<Caller, { kind: "person" }> => ({ kind: "person", sub: "s", perms, admin });

describe("a channel's visibility by creator", () => {
  it("supports all 16 combinations, even alongside older permissions, and matches the creator's account", () => {
    const summary = { channel: X, style: "bodycam", kind: "interrogation", createdBy: { sub: "s" } };
    const base = ["use", "edit.bodycam", "ideas.interrogation", "scripts.interrogation"];
    const sees = (caller: ReturnType<typeof person>, by: unknown) => ({
      idea: mayIdeaOf(caller, "interrogation", summary, "idea", by),
      thumbnail: mayIdeaOf(caller, "interrogation", summary, "thumbnail", by),
      script: mayReadScript(caller, summary, by),
      edit: mayWork(caller, shapeOf(summary), by),
    });
    for (let mask = 0; mask < 16; mask++) {
      const limited = PROJECT_TYPES.filter((_, i) => mask & (1 << i));
      const perms = [...base, ...limited.map((type) => `own.${X}.${type}`)];
      const expected = Object.fromEntries(PROJECT_TYPES.map((type) => [type, !limited.includes(type)]));
      expect(Object.values(sees(person(perms), { sub: "s" }))).not.toContain(true);
      for (const suffix of ["", ".label"]) {
        const caller = person([...perms, `channel.${X}${suffix}`]);
        expect(sees(caller, { sub: "teammate", name: "s" })).toEqual(expected);
        expect(sees(caller, undefined)).toEqual(expected);
        expect(Object.values(sees(caller, { sub: "s", name: "New name" }))).not.toContain(false);
        expect(Object.values(sees(person(caller.perms, true), null))).not.toContain(false);
      }
    }
  });

  const mutate = (path: string, args: object, who = "mixed") => post("/v1/cloud/convex", { kind: "mutation", path, args }, who);
  const scripts = (path: string, args: object, who = "mixed", kind = "query") => scriptCall("convex", { kind, path, args }, who);
  const url = (key: string, method = "GET") => post("/v1/cloud/r2/url", { key, method }, "mixed");
  const value = async <T = Record<string, string>[]>(response: Promise<Response>) => {
    const result = await (await response).json() as { status: string; value: T };
    expect(result).toMatchObject({ status: "success" });
    return result.value;
  };
  const other = { sub: "person-channel", name: "mixed" };
  const mine = { sub: "person-mixed", name: "Original name" };
  const summary = (channel: string) => ({ channel, style: "bodycam", kind: "interrogation" });
  const row = (channel: string, createdBy?: typeof mine) => ({ summary: summary(channel), ...(createdBy ? { createdBy } : {}) });
  const seed = async () => {
    await seedD1({
      projects: {
        self: { projectId: "mine", ...row(X, mine) },
        peer: { projectId: "peer", ...row(X, other) },
        old: { projectId: "unknown", ...row(X) },
        other: { projectId: "shared", ...row(Y, other) },
      },
      scripts: {
        self: { scriptId: "mine", ...row(Y, mine), changedAt: Date.now() },
        peer: { scriptId: "peer", ...row(Y, other), changedAt: Date.now() },
        other: { scriptId: "shared", ...row(X, other), changedAt: Date.now() },
      },
      ideas: {
        self: { ideaId: "mine", workspace: "bodycam", ...row(Y, mine) },
        peer: { ideaId: "peer", workspace: "bodycam", ...row(Y, other) },
        other: { ideaId: "shared", workspace: "bodycam", ...row(X, other) },
      },
    });
    for (const [thumbId, saved] of [["mine", row(X, mine)], ["peer", row(X, other)], ["shared", row(Y, other)]] as const) {
      await put(d1.db, "thumbnails", { thumbId, rev: 1, body: {}, updatedAt: 1, updatedBy: "mixed", ...saved });
    }
  };

  it.each([["ideas", "ideaId"], ["thumbnails", "thumbId"]] as const)(
    "reports a capped %s list even when none of the first thousand are visible",
    async (table, id) => {
      await seed();
      const list = () => value<{ rows: Record<string, string>[]; complete: boolean }>(
        ideas(`${table}:list`, "query", { withCoverage: true }, "mixed"),
      );
      const first = await list();
      expect(first.complete).toBe(true);
      expect(first.rows.map((row) => row[id]).sort()).toEqual(["mine", "shared"]);
      await d1.db.prepare(`WITH RECURSIVE copies(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM copies WHERE n < 1000)
        INSERT INTO "${table}" ("_id","_creationTime","${id}","workspace","rev","body","summary","updatedAt","updatedBy","createdBy")
        SELECT _id || n, _creationTime, "${id}" || n, workspace, rev, body, summary, 2000000000000+n, updatedBy, createdBy
        FROM "${table}", copies WHERE "${id}" = 'peer'`).run();
      expect(await list()).toEqual({ rows: [], complete: false });
    },
  );

  it("allows every script but only own edits on X, and the reverse on Y, including handoff and files", async () => {
    await seed();
    const visible = ["mine", "shared"];
    expect((await value(edit("edit:listProjects", {}, "mixed"))).map((r) => r.projectId).sort()).toEqual(visible);
    expect((await value(scripts("scripts:listScripts", {}))).map((r) => r.scriptId).sort()).toEqual(visible);
    expect((await value(ideas("ideas:list", "query", {}, "mixed"))).map((r) => r.ideaId).sort()).toEqual(visible);
    expect((await value(ideas("thumbnails:list", "query", {}, "mixed"))).map((r) => r.thumbId).sort()).toEqual(visible);
    const delta = await value<{ gone: string[]; scripts: { scriptId: string }[] }>(edit("scripts:scriptChanges", { since: Date.now() - 10_000 }, "mixed"));
    expect(delta.scripts.map((r) => r.scriptId).sort()).toEqual(visible);
    expect(delta.gone).toEqual(["peer"]);
    for (const id of ["mine", "shared", "peer"]) {
      const status = id === "peer" ? 403 : 200;
      expect((await edit("edit:getProject", { projectId: id }, "mixed")).status).toBe(status);
      expect((await scripts("scripts:getScript", { scriptId: id })).status).toBe(status);
      expect((await edit("scripts:getScript", { scriptId: id }, "mixed")).status).toBe(status);
      expect((await ideas("ideas:get", "query", { ideaId: id }, "mixed")).status).toBe(status);
      expect((await ideas("thumbnails:get", "query", { thumbId: id }, "mixed")).status).toBe(status);
      for (const key of [`edit/reviews/${id}/v1/video.mp4`, `edit/chats/${id}.json`, `edit/drafts/${id}.json`, `edit/ideas/${id}/a.png`, `edit/thumbnails/${id}/a.png`]) {
        expect((await url(key)).status, key).toBe(status);
        expect((await url(key, "PUT")).status, key).toBe(status);
      }
      expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/${id}/body/1-ff.json` }, "mixed")).status).toBe(status);
    }
    expect((await url("edit/thumbnails/assets/arrow.png")).status).toBe(200);
    expect((await edit("edit:getProject", { projectId: "unknown" }, "mixed")).status).toBe(403);
    expect((await edit("edit:getProject", { projectId: "peer" }, "channel")).status).toBe(200);
  });

  it("protects changes, moves, forced locks, reviews and Later under the same rules", async () => {
    await seed();
    for (const projectId of ["peer", "writer-peer"]) {
      expect((await mutate("edit:acquireLock", { projectId, holder: "Mac", force: true })).status).toBe(403);
    }
    await value(mutate("edit:acquireLock", { projectId: "writer-mine", holder: "Mac" }));
    expect((await mutate("edit:commitProject", { projectId: "peer", summary: summary(Y), actor: mine })).status).toBe(403);
    expect((await mutate("edit:commitProject", { projectId: "shared", summary: summary(X), actor: mine })).status).toBe(403);
    expect((await scripts("scripts:deleteScript", { scriptId: "peer", holder: "Mac" }, "mixed", "mutation")).status).toBe(403);
    expect((await scripts("scripts:clearRestore", { scriptId: "peer" }, "mixed", "mutation")).status).toBe(403);
    expect((await ideas("ideas:remove", "mutation", { ideaId: "peer" }, "mixed")).status).toBe(403);
    expect((await ideas("thumbnails:commit", "mutation", { thumbId: "peer", summary: summary(Y), body: {}, baseRev: 1, actor: mine }, "mixed")).status).toBe(403);
    for (const sourceId of ["peer", "mine"]) {
      await value(mutate("reviews:publish", { sourceId, title: "Cut", kind: "video", key: `edit/reviews/${sourceId}/v1/video.mp4`, meta: {} }, "admin"));
      for (const kind of ["edit", "script", "idea"]) await value(mutate("edit:setLater", { key: `${kind}:${sourceId}` }, "admin"));
    }
    expect((await edit("reviews:get", { sourceId: "peer" }, "mixed")).status).toBe(403);
    expect((await value(edit("reviews:open", {}, "mixed"))).map((r) => r.sourceId)).toEqual(["mine"]);
    const listed = await value<{ rows: {sourceId: string}[]; complete: boolean }>(edit("reviews:open", { withCoverage: true }, "mixed"));
    expect(listed.rows.map((row) => row.sourceId)).toEqual(["mine"]);
    expect(listed.complete).toBe(true);
    expect(await value(scripts("reviews:open", { withCoverage: true }))).toEqual({ rows: [], complete: true });

    // The raw query reaches its cap before filtering. An empty visible
    // page cannot authorize a computer to forget its older reviews.
    await d1.db.prepare(`WITH RECURSIVE copies(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM copies WHERE n < 1000)
      INSERT INTO "reviews" ("_id","_creationTime","app","sourceId","title","token","access","currentVersion","openCount","noteCount","createdBy","createdAt","updatedAt")
      SELECT _id || n, _creationTime, app, sourceId, title, token || n, access, currentVersion, openCount, noteCount, createdBy, createdAt, 2000000000000+n
      FROM "reviews", copies WHERE sourceId = 'peer'`).run();
    expect(await value(edit("reviews:open", { withCoverage: true }, "mixed"))).toEqual({ rows: [], complete: false });
    expect((await mutate("edit:setLater", { key: "edit:peer" })).status).toBe(403);
    expect((await value(edit("edit:listLater", {}, "mixed"))).map((r) => r.key).sort()).toEqual(["edit:mine", "idea:mine", "script:mine"]);
  });

  it("replaces a stale list once when Edit grants change, even when no script changed", async () => {
    await seed();
    await d1.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET "changedAt" = 1`).run();
    const at = Date.now() - 60_000;
    readCutOffsWith(async () => Response.json({ revoked: [{ sub: "person-mixed", at, aud: "edit" }] }));
    try {
      for (const ask of [
        (since: number) => edit("scripts:scriptChanges", { since }, "mixed"),
        (since: number) => scripts("scripts:scriptChanges", { since }),
      ]) {
        const fresh = await value<{ cursor: number; full: boolean; scripts: { scriptId: string }[] }>(ask(at - 1));
        expect(fresh.full).toBe(true);
        expect(fresh.scripts.map((row) => row.scriptId).sort()).toEqual(["mine", "shared"]);
        expect(await value(ask(fresh.cursor))).toMatchObject({ full: false, scripts: [] });
      }
    } finally {
      readCutOffsWith(async () => Response.json({ revoked: [] }));
    }
  });

  it("creates all four under All using the signed account and never transfers ownership on a teammate's save", async () => {
    await seedD1({});
    const args = { summary: summary(X), actor: other, baseRev: 0 };
    const upload = await value<string>(mutate("edit:uploadUrl", {}, "limited"));
    const response = await relay.fetch(new Request(upload, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" }), envOf());
    const { storageId } = await response.json() as { storageId: string };
    await value(mutate("edit:commitProject", { ...args, projectId: "new1", name: "New", storageId, holder: "Mac" }, "limited"));
    await value(scripts("scripts:commitScript", { ...args, scriptId: "new1", title: "New", bodyKey: `${SCRIPT_KEYS}scripts/new1/body/1.json`, bodySize: 2, files: [], holder: "Mac" }, "limited", "mutation"));
    await value(ideas("ideas:commit", "mutation", { ...args, ideaId: "new1", body: {}, workspace: "bodycam" }, "limited"));
    await value(ideas("thumbnails:commit", "mutation", { ...args, thumbId: "new1", body: {} }, "limited"));
    await value(ideas("thumbnails:commit", "mutation", { ...args, thumbId: "new1", body: {}, baseRev: 1 }, "channel"));
    const owner = { createdBy: { sub: "person-limited" } };
    expect(await value(edit("edit:getProject", { projectId: "new1" }, "limited"))).toMatchObject(owner);
    expect(await value(scripts("scripts:getScript", { scriptId: "new1" }, "limited"))).toMatchObject(owner);
    expect(await value(ideas("ideas:get", "query", { ideaId: "new1" }, "limited"))).toMatchObject(owner);
    expect(await value(ideas("thumbnails:get", "query", { thumbId: "new1" }, "limited"))).toMatchObject({ ...owner, rev: 2 });
  });
});

describe("a channel's projects: the channel alone (Nov 21)", () => {
  it("the kinds rule: a channel's by the channel (in full or by its label), any other by its kind, an admin all", () => {
    const onX = shapeOf({ style: "bodycam", channel: X });
    const subtitledOnX = shapeOf({ style: "bodycam", subtitles: true, channel: X });
    const onY = shapeOf({ style: "bodycam", channel: Y });
    const none = shapeOf({ style: "bodycam" });
    const footage = shapeOf({ style: "bodycam", footageOnly: true });
    const given = (name: string) => person(PEOPLE[name]!.perms, PEOPLE[name]!.admin);
    expect([onX, subtitledOnX, onY, none, footage].map((shape) => mayWork(given("channel"), shape, null))).toEqual([true, true, false, false, false]);
    expect([onX, subtitledOnX, onY, none, footage].map((shape) => mayWork(given("label"), shape, null))).toEqual([true, true, false, false, false]);
    expect([onX, subtitledOnX, onY, none, footage].map((shape) => mayWork(given("editor"), shape, null))).toEqual([false, false, false, true, true]);
    expect([onX, onY, none].map((shape) => mayWork(person(["use", "edit.bodycam", `channel.${X}`]), shape, null))).toEqual([true, false, true]);
    expect([onX, subtitledOnX, onY, none, footage].every((shape) => mayWork(given("admin"), shape, null))).toBe(true);
  });

  it("saved, opened and listed on the relay by the same rule", async () => {
    const projects = {
      px: { projectId: "px", summary: { style: "bodycam", channel: X }, createdBy: { sub: "person-channel" } },
      py: { projectId: "py", summary: { style: "bodycam", channel: Y } },
      pn: { projectId: "pn", summary: { style: "bodycam" } },
    };
    await seedD1({ projects });
    const commit = (projectId: string, summary: unknown, who: string) => edit("edit:commitProject", { projectId, baseRev: 0, summary }, who);
    for (const who of ["channel", "label"]) {
      expect((await commit("new1", { style: "bodycam", footageOnly: true, channel: X }, who)).status).toBe(200);
      expect((await commit("px", { style: "interrogation", channel: X }, who)).status).toBe(200);
      expect((await commit("new2", { style: "bodycam", channel: Y }, who)).status).toBe(403);
      expect((await commit("new3", { style: "bodycam" }, who)).status).toBe(403);
      expect((await commit("new4", { style: "bodycam", footageOnly: true }, who)).status).toBe(403);
      // Never over another's, nor moved off the channel into work of no channel.
      expect((await commit("pn", { style: "bodycam", channel: X }, who)).status).toBe(403);
      expect((await commit("px", { style: "bodycam" }, who)).status).toBe(403);
      expect((await edit("edit:getProject", { projectId: "px" }, who)).status).toBe(200);
      expect((await edit("edit:getProject", { projectId: "py" }, who)).status).toBe(403);
      expect((await edit("edit:getProject", { projectId: "pn" }, who)).status).toBe(403);
      const listed = (await (await edit("edit:listProjects", {}, who)).json()) as { value: { projectId: string }[] };
      expect(listed.value.map((card) => card.projectId)).toEqual(["px"]);
    }
    // Only the kind: no-channel work as before, no channel's.
    expect((await commit("new5", { style: "bodycam" }, "editor")).status).toBe(200);
    expect((await commit("new6", { style: "bodycam", channel: X }, "editor")).status).toBe(403);
    expect((await edit("edit:getProject", { projectId: "px" }, "editor")).status).toBe(403);
    expect((await edit("edit:getProject", { projectId: "pn" }, "editor")).status).toBe(200);
    // An admin: everything.
    for (const id of ["px", "py", "pn"]) expect((await edit("edit:getProject", { projectId: id }, "admin")).status).toBe(200);
    expect((await commit("py", { style: "bodycam", channel: Y }, "admin")).status).toBe(200);
  });

  it("a channel's project's own files (its review's, its chat) by the channel too", async () => {
    await seedD1({ projects: { px: { projectId: "px", summary: { style: "bodycam", channel: X } }, pn: { projectId: "pn", summary: { style: "bodycam" } } } });
    const url = (key: string, who: string, method = "GET") => post("/v1/cloud/r2/url", { key, method }, who);
    expect((await url("edit/reviews/px/v1/video.mp4", "channel")).status).toBe(200);
    expect((await url("edit/chats/px.json", "label", "PUT")).status).toBe(200);
    expect((await url("edit/reviews/pn/v1/video.mp4", "channel")).status).toBe(403);
    expect((await url("edit/reviews/px/v1/video.mp4", "editor")).status).toBe(403);
    expect((await url("edit/reviews/pn/v1/video.mp4", "editor")).status).toBe(200);
  });
});

describe("a channel's scripts: the channel alone (Nov 21)", () => {
  const scripts = {
    sx: { scriptId: "sx", summary: { kind: "interrogation", channel: X } },
    cx: { scriptId: "cx", summary: { kind: "foia", channel: X } },
    sy: { scriptId: "sy", summary: { kind: "interrogation", channel: Y } },
    sn: { scriptId: "sn", summary: { kind: "interrogation" } },
  };
  const commit = (scriptId: string, summary: unknown, who: string) => scriptCall("convex", { kind: "mutation", path: "scripts:commitScript", args: { scriptId, summary } }, who);

  it("made, saved, read and listed by who holds the channel, in full or by its label", async () => {
    await seedD1({ scripts });
    for (const who of ["channel", "label"]) {
      expect((await commit("new1", { kind: "interrogation", channel: X }, who)).status).toBe(200);
      expect((await commit("new2", { kind: "foia", channel: X }, who)).status).toBe(200);
      expect((await commit("sx", { kind: "courtroom", compilation: true, channel: X }, who)).status).toBe(200);
      expect((await commit("new3", { kind: "interrogation", channel: Y }, who)).status).toBe(403);
      expect((await commit("new4", { kind: "interrogation" }, who)).status).toBe(403);
      // A commit that says nothing of what it is makes a script of no channel: a kind of script, as before.
      expect((await scriptCall("convex", { kind: "mutation", path: "scripts:commitScript", args: { scriptId: "new5" } }, who)).status).toBe(403);
      expect((await commit("sn", { kind: "interrogation", channel: X }, who)).status).toBe(403);
      expect((await commit("sx", { kind: "interrogation" }, who)).status).toBe(403);
      expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/sx/body/1-ff.json` }, who)).status).toBe(200);
      expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/cx/body/2-ff.json`, method: "PUT" }, who)).status).toBe(200);
      expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/sy/body/1-ff.json` }, who)).status).toBe(403);
      expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/sn/body/1-ff.json` }, who)).status).toBe(403);
      expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/sn/body/2-ff.json`, method: "PUT" }, who)).status).toBe(403);
      // Its footage, as anyone who writes scripts.
      expect((await scriptCall("convex", { kind: "mutation", path: "edit:putMedia", args: { source: "drive:a" } }, who)).status).toBe(200);
      const listed = (await (await scriptCall("convex", { kind: "query", path: "scripts:listScripts" }, who)).json()) as { value: { scriptId: string }[] };
      expect(listed.value.map((row) => row.scriptId).sort()).toEqual(["cx", "sx"]);
      expect((await scriptCall("convex", { kind: "query", path: "scripts:getScript", args: { scriptId: "sy" } }, who)).status).toBe(403);
      // Restoring an archived script: its own channel's, never another's.
      expect((await scriptCall("convex", { kind: "mutation", path: "scripts:clearRestore", args: { scriptId: "sx" } }, who)).status).toBe(200);
      expect((await scriptCall("convex", { kind: "mutation", path: "scripts:clearRestore", args: { scriptId: "sn" } }, who)).status).toBe(403);
    }
  });

  it("only the kind: scripts of no channel as before, none of a channel's; an admin all", async () => {
    await seedD1({ scripts });
    expect((await commit("new1", { kind: "interrogation" }, "scripter")).status).toBe(200);
    expect((await commit("sn", { kind: "interrogation" }, "scripter")).status).toBe(200);
    expect((await commit("new2", { kind: "interrogation", channel: X }, "scripter")).status).toBe(403);
    expect((await commit("sx", { kind: "interrogation", channel: X }, "scripter")).status).toBe(403);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/sn/body/1-ff.json` }, "scripter")).status).toBe(200);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/sx/body/1-ff.json` }, "scripter")).status).toBe(403);
    const listed = (await (await scriptCall("convex", { kind: "query", path: "scripts:listScripts" }, "scripter")).json()) as { value: { scriptId: string }[] };
    expect(listed.value.map((row) => row.scriptId)).toEqual(["sn"]);
    // An editor of the style sees no channel's script either (Edit's list offers it only to who holds the channel).
    expect(mayReadScript(person(["use", "edit.interrogation"]), scripts.sx.summary, null)).toBe(false);
    expect(mayReadScript(person(["use", "edit.interrogation"]), scripts.sn.summary, null)).toBe(true);
    for (const id of ["sx", "sy", "sn", "cx"]) expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/${id}/body/1-ff.json` }, "admin")).status).toBe(200);
    expect((await commit("sy", { kind: "interrogation", channel: Y }, "admin")).status).toBe(200);
  });
});

describe("a channel's ideas and thumbnails: the channel alone (Nov 21)", () => {
  const rows = {
    ix: { ideaId: "ix", workspace: "interrogation", summary: { title: "x", channel: X } },
    ixb: { ideaId: "ixb", workspace: "bodycam", summary: { title: "x", channel: X } },
    iy: { ideaId: "iy", workspace: "interrogation", summary: { title: "y", channel: Y } },
    in: { ideaId: "in", workspace: "interrogation", summary: { title: "none" } },
  };
  const commit = (ideaId: string, summary: unknown, who: string, workspace = "interrogation") => ideas("ideas:commit", "mutation", { ideaId, workspace, baseRev: 0, body: {}, summary }, who);
  const listed = async (who: string) => ((await (await ideas("ideas:list", "query", {}, who)).json()) as { value: { ideaId: string }[] }).value.map((row) => row.ideaId);

  it("worked on by who holds the channel, whatever workspace they hold; no channel's by its workspace", async () => {
    for (const who of ["channel", "label"]) {
      await seedD1({ ideas: rows });
      expect((await listed(who)).sort()).toEqual(["ix", "ixb"]);
      expect((await commit("i-new", { title: "a", channel: X }, who)).status).toBe(200);
      expect((await commit("ix", { title: "a", channel: X }, who)).status).toBe(200);
      expect((await commit("i-new", { title: "a", channel: Y }, who)).status).toBe(403);
      expect((await commit("i-new", { title: "a" }, who)).status).toBe(403);
      expect((await commit("in", { title: "a", channel: X }, who)).status).toBe(403);
      expect((await commit("ix", { title: "a" }, who)).status).toBe(403);
      expect((await ideas("ideas:get", "query", { ideaId: "ixb" }, who)).status).toBe(200);
      expect((await ideas("ideas:get", "query", { ideaId: "iy" }, who)).status).toBe(403);
      expect((await ideas("ideas:get", "query", { ideaId: "in" }, who)).status).toBe(403);
      expect((await ideas("ideas:remove", "mutation", { ideaId: "ix" }, who)).status).toBe(200);
      expect((await ideas("ideas:remove", "mutation", { ideaId: "in" }, who)).status).toBe(403);
      // Thumbnails pass the relay's gate.
      expect((await ideas("thumbnails:list", "query", {}, who)).status).toBe(200);
    }
    await seedD1({ ideas: rows });
    // Only the workspace: its own no-channel ideas, no channel's.
    expect((await commit("i-new", { title: "a" }, "ideas")).status).toBe(200);
    expect((await commit("i-new2", { title: "a", channel: X }, "ideas")).status).toBe(403);
    expect((await ideas("ideas:get", "query", { ideaId: "ix" }, "ideas")).status).toBe(403);
    expect((await listed("ideas")).sort()).toEqual(["i-new", "in"]);
    // Someone with neither works on no ideas at all.
    expect((await ideas("ideas:list", "query", {}, "editor")).status).toBe(403);
    expect((await listed("admin")).sort()).toEqual(["i-new", "in", "ix", "ixb", "iy"]);
  });

  it("their pictures, and the team's thumbnail pictures, for who works on ideas at all, a channel given included", () => {
    expect(mayIdeas(person(["use", `channel.${X}`]))).toBe(true);
    expect(mayIdeas(person(["use", `channel.${X}.label`]))).toBe(true);
    expect(mayIdeas(person(["use", "edit.bodycam"]))).toBe(false);
    expect(ideaRefused(person(["use", `channel.${X}`]), "edit/ideas/ix/a.png")).toBeNull();
    expect(ideaRefused(person(["use", `channel.${X}.label`]), "edit/thumbnails/t1/a.png")).toBeNull();
    expect(ideaRefused(person(["use", "edit.bodycam"]), "edit/ideas/ix/a.png")).toMatch(/can't work on ideas/);
    expect(ideaRefused(person(["use"], true), "edit/ideas/ix/a.png")).toBeNull();
  });
});

describe("what comes with a channel's work, and what doesn't (Nov 21)", () => {
  it("imports from Trello and YouTube, and voice-overs, for who holds a channel; never for `use` or subtitles alone", async () => {
    for (const perms of [["use", `channel.${X}`], ["use", `channel.${X}.label`], ["use", "edit.bodycam"]]) expect(mayVoice(person(perms))).toBe(true);
    for (const perms of [["use"], ["use", "video.subtitles"], ["use", "scripts.foia"]]) expect(mayVoice(person(perms))).toBe(false);
    // On the route itself: refused before Trello is asked.
    vi.stubGlobal("fetch", async () => Response.json({ id: "c", name: "Case", desc: "", url: "", attachments: [] }));
    const trello = { ...envOf(), TRELLO_API_KEY: "k", TRELLO_TOKEN: "t" } as Env;
    const asked = (who: string) => relay.fetch(new Request("https://relay.test/v1/trello/card?card=AbC123x", { headers: { authorization: `Bearer ${tokens[who]}` } }), trello);
    for (const who of ["channel", "label", "editor", "scripter", "admin"]) expect((await asked(who)).status).toBe(200);
    for (const who of ["ideas", "subtitler"]) expect((await asked(who)).status).toBe(403);
    for (const who of ["ideas", "subtitler"]) expect((await get("/v1/youtube/check?ids=dQw4w9WgXcQ", who)).status).toBe(403);
  });

  it("a channel's own files keep their rule: read in full, written by a teacher, never by its label alone", () => {
    const key = `edit/channels/${X}/watermark/${"a".repeat(64)}.png`;
    expect(channelRefused(person(["use", `channel.${X}`]), "read", key)).toBeNull();
    expect(channelRefused(person(["use", `channel.${X}`]), "write", key)).toMatch(/teacher/);
    expect(channelRefused(person(["use", `channel.${X}.label`]), "read", key)).toMatch(/in full/);
    expect(channelRefused(person(["use", "edit.bodycam"]), "read", key)).toMatch(/in full/);
  });
});
