// What the relay forgets on its own: reports over 30 days old on R2 (apps/relay/src/reports_sweep.ts), and the change
// log's day-old sightings of computers (db/machine-history.ts).
import { afterEach, describe, expect, it, vi } from "vitest";

import { local } from "../../../relay/src/db/local";
import { MACHINE_HISTORY_MS, pruneMachineHistory } from "../../../relay/src/db/machine-history";
import { r2Config } from "../../../relay/src/r2";
import { REPORTS_KEPT_MS, reportDue, sweepReports } from "../../../relay/src/reports_sweep";

const NOW = Date.UTC(2026, 11, 23);
const DAY = 86_400_000;
const R2 = r2Config({ R2_BUCKET: "bucket", R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "id", R2_SECRET_ACCESS_KEY: "secret" })!;

/** R2 with these files under `edit/reports/`, listed two at a time; a DELETE answers only the version it names. */
function bucket(files: Record<string, number>) {
  const objects = new Map(Object.entries(files).map(([key, days]) => [key, { at: NOW - days * DAY, etag: `"${key}"` }]));
  const asked: string[] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: string, init?: RequestInit) => {
    const url = new URL(input);
    if (init?.method === "DELETE") {
      const key = decodeURIComponent(url.pathname.replace(/^\/bucket\//, ""));
      asked.push(key);
      const found = objects.get(key);
      if (!found) return new Response("", { status: 404 });
      if (new Headers(init.headers).get("if-match") !== found.etag) return new Response("", { status: 412 });
      objects.delete(key);
      return new Response(null, { status: 204 });
    }
    expect(url.searchParams.get("prefix")).toBe("edit/reports/");
    const after = url.searchParams.get("continuation-token") ?? "";
    const left = [...objects].filter(([key]) => key > after).sort(([a], [b]) => (a < b ? -1 : 1));
    const page = left.slice(0, 2);
    const rows = page.map(([key, { at, etag }]) => `<Contents><Key>${key}</Key><LastModified>${new Date(at).toISOString()}</LastModified><ETag>${etag.replace(/"/g, "&quot;")}</ETag><Size>1</Size></Contents>`);
    return new Response(`<ListBucketResult>${rows.join("")}<IsTruncated>${left.length > 2}</IsTruncated><NextContinuationToken>${page.at(-1)?.[0] ?? ""}</NextContinuationToken></ListBucketResult>`);
  }));
  return { objects, asked };
}
afterEach(() => vi.unstubAllGlobals());

const FILES = {
  "edit/reports/2026-11-01/problem.txt": 52,
  "edit/reports/crashes/studio/a.txt": 31,
  "edit/reports/latest/away.txt": 40,
  "edit/reports/latest/studio.txt": 0,
  "edit/reports/logs/studio/1.log.gz": 30,
  "edit/reports/logs/studio/2.log.gz": 90,
};

describe("the reports sweep", () => {
  it("deletes what's over 30 days old, and nothing a computer that's still on sent", async () => {
    const { objects } = bucket(FILES);
    expect(await sweepReports(R2, { on: true, now: NOW })).toEqual({ on: true, kept: 2, due: 4, deleted: 4, failed: 0 });
    expect([...objects.keys()].sort()).toEqual(["edit/reports/latest/studio.txt", "edit/reports/logs/studio/1.log.gz"]);
  });

  it("deletes nothing on a dry run, and only so many a run", async () => {
    const { objects, asked } = bucket(FILES);
    expect(await sweepReports(R2, { on: false, now: NOW })).toMatchObject({ on: false, due: 4, deleted: 0 });
    expect(asked).toEqual([]);
    expect(await sweepReports(R2, { on: true, now: NOW, most: 1 })).toMatchObject({ due: 1, deleted: 1 });
    expect(objects.size).toBe(5);
  });

  it("only ever names a report R2 says is old, by its version", () => {
    const old = NOW - REPORTS_KEPT_MS - 1;
    expect(reportDue({ key: "edit/reports/a.txt", at: old, etag: "x" }, NOW)).toBe(true);
    expect(reportDue({ key: "edit/reports/a.txt", at: NOW - REPORTS_KEPT_MS, etag: "x" }, NOW)).toBe(false);
    expect(reportDue({ key: "edit/reports/a.txt", at: Number.NaN, etag: "x" }, NOW)).toBe(false);
    expect(reportDue({ key: "edit/reports/a.txt", at: old, etag: "" }, NOW)).toBe(false);
    expect(reportDue({ key: "edit/media/a.mp4", at: old, etag: "x" }, NOW)).toBe(false);
    expect(reportDue({ key: "edit/reports/", at: old, etag: "x" }, NOW)).toBe(false);
  });
});

describe("the change log's sightings of computers", () => {
  it("go after a day, each computer's newest kept, and every other table's stay", async () => {
    const d1 = await local();
    try {
      await d1.db.prepare('DELETE FROM "_changes"').run();
      const old = NOW - MACHINE_HISTORY_MS - 1;
      const add = (at: number, tbl: string, rowId: string) => d1.db.prepare(`INSERT INTO "_changes" ("at", "tbl", "rowId", "op", "row") VALUES (?, ?, ?, 'update', '{}')`).bind(at, tbl, rowId);
      await d1.db.batch([
        ...Array.from({ length: 7 }, () => add(old, "accountMachines", "a")),
        add(old, "accountMachines", "b"),
        add(old, "accountMachines", "gone"),
        add(old, "editNotes", "a"),
        add(old, "editNotes", "a"),
        add(NOW - 1000, "accountMachines", "a"),
        add(NOW, "accountMachines", "a"),
      ]);
      const newest = () => d1.db.prepare('SELECT "tbl", "rowId", max("seq") AS "seq" FROM "_changes" GROUP BY "tbl", "rowId" ORDER BY "tbl", "rowId"').all();
      const before = (await newest()).results;
      expect(await pruneMachineHistory(d1.db, { now: NOW, page: 3 })).toBe(7);
      expect((await newest()).results).toEqual(before);
      const left = (await d1.db.prepare('SELECT "tbl", "rowId" FROM "_changes" ORDER BY "seq"').all()).results;
      expect(left).toEqual([
        { tbl: "accountMachines", rowId: "b" },
        { tbl: "accountMachines", rowId: "gone" },
        { tbl: "editNotes", rowId: "a" },
        { tbl: "editNotes", rowId: "a" },
        { tbl: "accountMachines", rowId: "a" },
        { tbl: "accountMachines", rowId: "a" },
      ]);
      expect(await pruneMachineHistory(d1.db, { now: NOW })).toBe(0);
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});
