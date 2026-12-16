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
import { clearedMedia, due, footageOf, plan, refetchable, type SweepProject } from "../../../relay/src/db/ports/footage-plan";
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

describe("when footage is due (Dec 16: Done 7 days; not Done but untouched 15)", () => {
  const at = (days: number, done: boolean): SweepProject => ({ ...project(), updatedAt: NOW - days * DAY, doneAt: done ? NOW - days * DAY : null });
  const planOf = (one: SweepProject) => plan({ now: NOW, projects: [one], scripts: [], held: new Map(), registry: new Map() });

  it("clears a Done project's footage after 7 days, not 6", () => {
    expect(due(at(6, true), NOW)).toBe(false);
    expect(due(at(7, true), NOW)).toBe(true);
  });

  it("clears an untouched project that isn't Done after 15 days, but only footage that can be fetched again", () => {
    expect(due(at(14, false), NOW)).toBe(false);
    expect(due(at(15, false), NOW)).toBe(true);
    const [planned] = planOf(at(15, false));
    expect(planned!.units.map((unit) => unit.base)).toEqual([`sha256:${HEX}`]);
    expect(planned!.kept).toEqual([expect.objectContaining({ base: `sha256:${OTHER}`, why: "a file from someone's disk, in a project that isn't Done" })]);
    // Done, the same disk's file waits 30 days, as before Dec 16; what can be fetched again goes at 7.
    const [done] = planOf(at(15, true));
    expect(done!.units.map((unit) => unit.base)).toEqual([`sha256:${HEX}`]);
    expect(done!.kept).toEqual([expect.objectContaining({ base: `sha256:${OTHER}`, why: "a file that can't be fetched again, kept 30 days" })]);
    expect(planOf(at(30, true))[0]!.units.map((unit) => unit.base).sort()).toEqual([`sha256:${HEX}`, `sha256:${OTHER}`].sort());
  });
});

describe("the footage sweep keeps where footage came from", () => {
  it("reads each medium's origin from the body and records it, with its link, on what it clears", () => {
    const footage = footageOf(body)!;
    expect(footage.media.map((one) => one.origin)).toEqual(["drive:1AbCdEfGhIjKlMn#61.061333-120.5", undefined]);
    const [planned] = plan({ now: NOW, projects: [project(footage)], scripts: [], held: new Map(), registry: new Map() });
    expect(planned!.units.map((unit) => [unit.base, refetchable(unit)])).toEqual([
      [`sha256:${HEX}`, true],
      [`sha256:${OTHER}`, false],
    ]);
    expect(clearedMedia(planned!).map((one) => one.source)).toEqual([
      { kind: "local", id: `sha256:${HEX}`, url: "https://drive.google.com/file/d/1AbCdEfGhIjKlMn/view", origin: "drive:1AbCdEfGhIjKlMn#61.061333-120.5" },
      { kind: "local", id: `sha256:${OTHER}` },
    ]);
  });

  it("footage:clear takes the origin and keeps it on the row", async () => {
    const d1 = await local();
    try {
      const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
      await d1.db.batch([...numbers].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
      const put = async (db: D1, table: string, fields: Record<string, unknown>) => {
        const id = encode(numbers.get(table)!, crypto.getRandomValues(new Uint8Array(16)));
        const { row, problems } = rowOf(table, stringify({ _id: id, _creationTime: NOW, ...fields }));
        expect(problems).toEqual([]);
        const { sql, values } = insertOf(table, { ...row, ...(table === "_storage" ? { key: bodyKey(id) } : {}) });
        await db.prepare(sql).bind(...values).run();
        return id;
      };
      const storage = await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-p1-1" });
      await put(d1.db, "editProjects", { projectId: "p1-1", name: "Done", rev: 3, body: storage, bodySize: 2, updatedAt: NOW - 40 * DAY, updatedBy: "Sphe's Mac", summary: {} });
      await put(d1.db, "editLater", { key: "edit:p1-1", done: true, at: NOW - 40 * DAY, by: { sub: "person-s", name: "Sphe" } });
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
