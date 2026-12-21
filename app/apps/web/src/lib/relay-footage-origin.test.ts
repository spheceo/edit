// The footage sweep keeps where each medium came from (footage-plan.ts, footage.ts): an import's `sha256:` source
// names no place, so the media's `origin` (a Drive file, a YouTube video, an excerpt's seconds of it) goes on the
// project's row with what was cleared, and Edit fetches it again from there.

import { describe, expect, it } from "vitest";

import { stringify } from "../../../relay/src/db/cjson";
import type { D1 } from "../../../relay/src/db/d1";
import { bodyKey } from "../../../relay/src/db/bodies";
import { encode } from "../../../relay/src/db/ids";
import { local } from "../../../relay/src/db/local";
import type { PortCtx } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { clearedIds, clearedMedia, due, footageOf, plan, refetchable, type SweepProject } from "../../../relay/src/db/ports/footage-plan";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";

const NOW = 1_800_000_000_000;
const DAY = 86_400_000;
const HEX = "a".repeat(64);
const OTHER = "b".repeat(64);

const body = JSON.stringify({
  media: [
    {
      id: "m1",
      name: "bodycam.mp4",
      kind: "video",
      origin: "drive:1AbCdEfGhIjKlMn#61.061333-120.5",
      cloud: { source: `sha256:${HEX}`, original: `edit/originals/sha256/${HEX}/bodycam.mp4`, proxy: `edit/proxies/sha256/${HEX}.mp4`, size: 900 },
    },
    {
      id: "m2",
      name: "from a disk.mov",
      kind: "video",
      cloud: { source: `sha256:${OTHER}`, original: `edit/originals/sha256/${OTHER}/from a disk.mov`, proxy: `edit/proxies/sha256/${OTHER}.mp4`, size: 100 },
    },
  ],
});

const project = (footage = footageOf(body)): SweepProject => ({
  projectId: "p1-1",
  name: "Done",
  rev: 3,
  updatedAt: NOW - 40 * DAY,
  openedAt: null,
  doneAt: NOW - 40 * DAY,
  archived: false,
  cleared: false,
  lockedUntil: null,
  footage,
});

async function seedFootageDb(db: D1) {
  const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
  await db.batch([...numbers].map(([name, number]) => db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  return async (table: string, fields: Record<string, unknown>) => {
    const id = encode(numbers.get(table)!, crypto.getRandomValues(new Uint8Array(16)));
    const { row, problems } = rowOf(table, stringify({ _id: id, _creationTime: NOW, ...fields }));
    expect(problems).toEqual([]);
    const { sql, values } = insertOf(table, { ...row, ...(table === "_storage" ? { key: bodyKey(id) } : {}) });
    await db.prepare(sql).bind(...values).run();
    return id;
  };
}

describe("automatic settling and the legacy fallback", () => {
  const at = (days: number, done: boolean): SweepProject => ({ ...project(), updatedAt: NOW - days * DAY, doneAt: done ? NOW - days * DAY : null });
  const planOf = (one: SweepProject) => plan({ now: NOW, projects: [one], scripts: [], held: new Map(), registry: new Map() });

  it("never counts a recovery link as a second file already released", () => {
    const media = [{ key: `edit/originals/sha256/${HEX}/a.mp4`, source: { id: `sha256:${HEX}`, origin: "drive:1AbCdEfGhIjKlMn" } }];
    expect([...clearedIds({ media, targets: [] })]).toEqual([`sha256:${HEX}`]);
  });

  it("gives Done and automatically settled edits nine full idle days", () => {
    expect(due(at(8, true), NOW)).toBe(false);
    expect(due(at(9, true), NOW)).toBe(true);
    const tracked = { ...at(1, false), activityAt: NOW - 9 * DAY };
    expect(due(tracked, NOW - 1)).toBe(false);
    expect(due(tracked, NOW)).toBe(true);
    expect(due({ ...tracked, activityAt: NOW - DAY }, NOW)).toBe(false);
    expect(due({ ...tracked, legacySeenAt: NOW }, NOW)).toBe(true);
    expect(due({ ...at(20, false), legacySeenAt: NOW }, NOW)).toBe(false);
    expect(due({ ...tracked, lockedUntil: NOW + 1 }, NOW)).toBe(false);
    expect(due({ ...tracked, reviewAt: NOW - DAY }, NOW)).toBe(false);
    expect(due({ ...tracked, openNotes: 1 }, NOW)).toBe(false);
  });

  it("clears an untouched project that isn't Done after 15 days, but only footage that can be fetched again", () => {
    expect(due(at(14, false), NOW)).toBe(false);
    expect(due(at(15, false), NOW)).toBe(true);
    const [planned] = planOf(at(15, false));
    expect(planned!.units.map((unit) => unit.base)).toEqual([`sha256:${HEX}`]);
    expect(planned!.kept).toEqual([expect.objectContaining({ base: `sha256:${OTHER}`, why: "no recoverable source link" })]);
    for (const days of [9, 15, 30, 365]) {
      const [done] = planOf(at(days, true));
      expect(done!.units.map((unit) => unit.base)).toEqual([`sha256:${HEX}`]);
      expect(done!.kept[0]?.why).toBe("no recoverable source link");
    }
  });

  it("protects every copy if one project cannot restore the same recording", () => {
    const other = { ...at(60, true), projectId: "other", footage: footageOf(body.replace("drive:1AbCdEfGhIjKlMn#61.061333-120.5", "drive:bad#9-4")) };
    const plans = plan({ now: NOW, projects: [at(45, true), other], scripts: [], held: new Map(), registry: new Map() });
    expect(plans).toHaveLength(2);
    expect(plans.flatMap((one) => one.units)).toEqual([]);
  });

  it("keeps an original another project plays directly, even when one owner could fetch it again", () => {
    const direct = JSON.stringify({
      media: [{
        id: "d1",
        name: "bodycam.mp4",
        kind: "video",
        cloud: { source: `sha256:${HEX}`, original: `edit/originals/sha256/${HEX}/bodycam.mp4`, proxy: `edit/originals/sha256/${HEX}/bodycam.mp4`, size: 900 },
      }],
    });
    const other = { ...at(10, true), projectId: "other", footage: footageOf(direct) };
    const plans = plan({ now: NOW, projects: [at(10, true), other], scripts: [], held: new Map(), registry: new Map() });
    expect(plans.flatMap((one) => one.units)).toEqual([]);
    expect(plans[0]!.kept).toContainEqual(expect.objectContaining({ base: `sha256:${HEX}`, why: "no recoverable source link" }));
  });
});

describe("the footage sweep keeps where footage came from", () => {
  it("reads each medium's origin from the body and records it, with its link, on what it clears", () => {
    const footage = footageOf(body)!;
    expect(footage.media.map((one) => one.origin)).toEqual(["drive:1AbCdEfGhIjKlMn#61.061333-120.5", undefined]);
    const [planned] = plan({ now: NOW, projects: [project(footage)], scripts: [], held: new Map(), registry: new Map() });
    expect(planned!.units.map((unit) => [unit.base, refetchable(unit)])).toEqual([
      [`sha256:${HEX}`, true],
    ]);
    expect(clearedMedia(planned!).map((one) => one.source)).toEqual([
      { kind: "local", id: `sha256:${HEX}`, url: "https://drive.google.com/file/d/1AbCdEfGhIjKlMn/view", origin: "drive:1AbCdEfGhIjKlMn#61.061333-120.5" },
    ]);
  });

  it("footage:clear takes the origin and keeps it on the row", async () => {
    const d1 = await local();
    try {
      const put = await seedFootageDb(d1.db);
      const storage = await put("_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-p1-1" });
      await put("editProjects", { projectId: "p1-1", name: "Done", rev: 3, body: storage, bodySize: 2, updatedAt: NOW - 40 * DAY, updatedBy: "Sphe's Mac", summary: {} });
      await put("editLater", { key: "edit:p1-1", done: true, at: NOW - 40 * DAY, by: { sub: "person-s", name: "Sphe" } });
      const [planned] = plan({ now: NOW, projects: [project()], scripts: [], held: new Map(), registry: new Map() });
      const ctx: PortCtx = { db: d1.db, now: () => NOW, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "https://relay.test" };
      const args = {
        projects: [
          {
            projectId: "p1-1",
            rev: 3,
            lastActive: NOW - 40 * DAY,
            media: clearedMedia(planned!),
            targets: planned!.units.flatMap((unit) => unit.targets),
            sources: planned!.units.flatMap((unit) => unit.sources),
            freedBytes: 1000,
          },
        ],
      };
      expect(await answerOf("footage:clear", "mutation", ctx, args, { internal: true })).toEqual({ status: "success", value: { cleared: 1 } });
      const row = await d1.db.prepare('SELECT "footageCleared" FROM "editProjects" WHERE "projectId" = ?').bind("p1-1").first<{ footageCleared: string }>();
      expect(JSON.parse(row!.footageCleared).media[0].source.origin).toBe("drive:1AbCdEfGhIjKlMn#61.061333-120.5");
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});


describe("the footage sweep clears a master's kept source with its project", () => {
  const source = `sha256:${HEX}`;
  const copy = `${source}#source`;
  const folder = `edit/originals/sha256/${HEX}`;
  const masterKey = `${folder}/bodycam.master.mp4`;
  const sourceKey = `${folder}/source/bodycam.mov`;
  const medium = (JSON.parse(body).media as { cloud: { original: string } }[])[0]!;
  const bodyWithMaster = (origin?: string) => JSON.stringify({
    media: [{ ...medium, ...(origin === undefined ? {} : { origin }), cloud: { ...medium.cloud, original: masterKey } }],
  });

  it.each([
    { name: "both projects have been Done for 30 days", secondDone: 30, masterReady: true, objectExists: true, cleared: 2 },
    { name: "a project's other footage was already cleared", secondDone: 30, masterReady: true, objectExists: true, partial: true, cleared: 2 },
    { name: "one project has been Done for 29 days", secondDone: 29, masterReady: true, objectExists: true, cleared: 0 },
    { name: "one project is still in progress after 40 idle days", secondDone: null, masterReady: true, objectExists: true, cleared: 0 },
    { name: "Drive has the size of the source its master was made from", secondDone: 30, masterReady: true, objectExists: true, driveSize: 2400, cleared: 2 },
    { name: "Drive's file is another size", secondDone: 30, masterReady: true, objectExists: true, driveSize: 900, cleared: 0 },
    { name: "a source link no longer works", secondDone: 30, masterReady: true, objectExists: true, available: false, cleared: 0 },
    { name: "the master is registered but unready", secondDone: 30, masterReady: false, objectExists: true, cleared: 0 },
    { name: "the master is absent from R2 despite its ready flag", secondDone: 30, masterReady: true, objectExists: false, cleared: 0 },
  ])("$name", async ({ secondDone, masterReady, objectExists, partial, available, driveSize, cleared }) => {
    const d1 = await local();
    try {
      const put = await seedFootageDb(d1.db);
      const storage = await put("_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-p1-1" });
      const oldTarget = "edit/originals/drive/oldFootage/camera.mov";
      const footageCleared = partial ? { at: NOW - 10 * DAY, media: [], targets: [oldTarget], freedBytes: 10 } : undefined;
      for (const [projectId, done] of [["p1-1", 40], ["p2-1", secondDone]] as const) {
        await put("editProjects", { projectId, name: projectId, rev: 3, body: storage, bodySize: 2, updatedAt: NOW - 40 * DAY, updatedBy: "Sphe's Mac", summary: {}, ...(partial ? { footageCleared } : {}) });
        if (done !== null) await put("editLater", { key: `edit:${projectId}`, done: true, at: NOW - done * DAY, by: { sub: "person-s", name: "Sphe" } });
      }
      const addMedia = (source: string, originalKey: string, originalReady: boolean, size = 900) =>
        put("editMedia", { source, name: "bodycam.mov", originalKey, originalReady, proxyReady: false, size, createdAt: NOW - 40 * DAY, updatedAt: NOW - 40 * DAY });
      await addMedia(source, masterKey, masterReady);
      await addMedia(copy, sourceKey, true, 2400);
      const ctx: PortCtx = {
        db: d1.db,
        now: () => NOW,
        random: (n) => crypto.getRandomValues(new Uint8Array(n)),
        origin: "https://relay.test",
        files: {
          // A whole file has a size to check. An excerpt (the other cases) is judged by its link alone.
          text: async () => bodyWithMaster(driveSize === undefined ? undefined : "drive:1AbCdEfGhIjKlMn"),
          delete: async () => {},
          url: async (key) => key,
          exists: async (key) => key === masterKey && objectExists,
          canRestore: async (_source, size) => available !== false && (driveSize === undefined || size === driveSize),
        },
      };
      expect(await answerOf("footage:sweep", "action", ctx, { scriptShared: [] })).toMatchObject({ status: "success", value: { cleared } });
      const queued = async () => (await d1.db.prepare('SELECT "target" FROM "cleanup"').all<{ target: string }>()).results.map((row) => row.target);
      const row = await d1.db.prepare('SELECT "originalReady" FROM "editMedia" WHERE "source" = ?').bind(copy).first();
      if (cleared > 0) {
        expect(await queued()).toEqual(expect.arrayContaining([masterKey, `${folder}/source/`]));
        expect(row).toBeNull();
        if (partial) {
          const project = await d1.db.prepare('SELECT "footageCleared" FROM "editProjects" WHERE "projectId" = ?').bind("p2-1").first<{ footageCleared: string }>();
          expect(JSON.parse(project!.footageCleared).targets).toEqual(expect.arrayContaining([oldTarget, masterKey, `${folder}/source/`]));
        }
        // Reimporting the deleted registry row cancels the pending prefix deletion.
        expect(await answerOf("edit:putMedia", "mutation", ctx, { source: copy, originalKey: sourceKey, originalReady: true, name: "bodycam.mov", size: 900 })).toMatchObject({ status: "success" });
        expect(await queued()).not.toContain(`${folder}/source/`);
      } else {
        expect(await queued()).toEqual([]);
        expect(row).toMatchObject({ originalReady: 1 });
      }
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});
