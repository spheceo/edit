// Idle scripts archived beside the footage sweep (relay db/ports/script-archive.ts, script-archive-plan.ts): a script
// untouched 15 days whose every recording can be told to come back has its footage queued for deletion, its row marked
// archived, and the archive stays until a Mac says the footage is back.

import { describe, expect, it } from "vitest";

import { stringify } from "../../../relay/src/db/cjson";
import type { D1 } from "../../../relay/src/db/d1";
import { encode } from "../../../relay/src/db/ids";
import { local } from "../../../relay/src/db/local";
import type { FileStore, PortCtx } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { archiveScripts } from "../../../relay/src/db/ports/script-archive";
import { ARCHIVED_BY, footageOf, scriptFootageTarget, whyNotBack, whyNotYet, type ArchiveScript } from "../../../relay/src/db/ports/script-archive-plan";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";

const NOW = 1_800_000_000_000;
const DAY = 86_400_000;
const YT = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
const DRIVE = "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view";

const key = (id: string, name: string) => `writer/scripts/${id}/files/u-1/${name}`;

const script = (over: Partial<ArchiveScript> = {}): ArchiveScript => ({
  scriptId: "abc1",
  title: "Idle",
  rev: 4,
  updatedAt: NOW - 20 * DAY,
  changedAt: NOW - 20 * DAY,
  laterAt: null,
  lockedUntil: null,
  deleted: false,
  archived: false,
  kind: "compilation",
  status: "ready",
  files: [
    { name: "proxy.mp4", key: key("abc1", "proxy.mp4"), size: 5_000 },
    { name: "edit-shared.json", key: key("abc1", "edit-shared.json"), size: 10 },
  ],
  ...over,
});

describe("which scripts the archive takes (Dec 16: untouched 15 days, nobody on it, its recordings can come back)", () => {
  it("waits for 15 untouched days, counting a Done mark, and for nobody to hold it", () => {
    expect(whyNotYet(script(), NOW)).toBeNull();
    expect(whyNotYet(script({ updatedAt: NOW - 14 * DAY }), NOW)).toBe("touched in the last 15 days");
    expect(whyNotYet(script({ laterAt: NOW - 3 * DAY }), NOW)).toBe("touched in the last 15 days");
    expect(whyNotYet(script({ lockedUntil: NOW + 60_000 }), NOW)).toBe("someone has it open");
    expect(whyNotYet(script({ lockedUntil: NOW - 60_000 }), NOW)).toBeNull();
  });

  it("leaves a disk's file, a commentary, an unfinished import, a deleted or archived script, and one with no footage", () => {
    expect(whyNotYet(script({ kind: "file" }), NOW)).toBe("a file from someone's disk");
    expect(whyNotYet(script({ kind: "commentary" }), NOW)).toBe("a commentary");
    expect(whyNotYet(script({ status: "importing" }), NOW)).toBe("not ready");
    expect(whyNotYet(script({ deleted: true }), NOW)).toBe("deleted");
    expect(whyNotYet(script({ archived: true }), NOW)).toBe("archived already");
    expect(whyNotYet(script({ files: [{ name: "edit-shared.json", key: key("abc1", "edit-shared.json"), size: 10 }] }), NOW)).toBe("no footage in the cloud");
  });

  it("frees only footage under the script's own files, never its body or small files", () => {
    const files = [
      { name: "proxy.mp4", key: key("abc1", "proxy.mp4"), size: 1 },
      { name: "pieces/00.mp4", key: key("abc1", "pieces/00.mp4"), size: 1 },
      { name: "exact/stretch.m4a", key: key("abc1", "exact/stretch.m4a"), size: 1 },
      { name: "transcript.json", key: key("abc1", "transcript.json"), size: 1 },
      { name: "edit-shared.json", key: key("abc1", "edit-shared.json"), size: 1 },
      { name: "other.mp4", key: key("abc2", "other.mp4"), size: 1 },
      { name: "body.mp4", key: "writer/scripts/abc1/body.mp4", size: 1 },
    ];
    expect(footageOf({ scriptId: "abc1", files }).map((file) => file.name)).toEqual(["proxy.mp4", "pieces/00.mp4", "exact/stretch.m4a"]);
    expect(scriptFootageTarget("writer/scripts/abc1/files/u-1/proxy.mp4")).toBe(true);
    expect(scriptFootageTarget("writer/scripts/abc1/files/u-1/transcript.json")).toBe(false);
    expect(scriptFootageTarget("writer/scripts/abc1/files/../../x/proxy.mp4")).toBe(false);
    expect(scriptFootageTarget("writer/scripts/abc1/files/")).toBe(false);
    expect(scriptFootageTarget("writer/scripts/abc1/proxy.mp4")).toBe(false);
    expect(scriptFootageTarget("edit/originals/sha256/x/proxy.mp4")).toBe(false);
    expect(scriptFootageTarget("writer/scripts/abc1/files/u-1/proxy.mp4", "abc2")).toBe(false);
  });

  it("archives only what it can tell will come back the same", () => {
    const none = { shared: null, manifest: null, videos: null };
    const shared = JSON.stringify([{ source: "youtube:dQw4w9WgXcQ", key: "edit/originals/youtube/dQw4w9WgXcQ/v.mp4", file: null }]);
    expect(whyNotBack({ kind: "youtube", files: [] }, { ...none, shared })).toBeNull();
    expect(whyNotBack({ kind: "youtube", files: [] }, { ...none, shared: "[]" })).toBe("it names no YouTube video");
    expect(whyNotBack({ kind: "youtube", files: [] }, none)).toBe("its edit-shared.json couldn't be read");

    const videos = (urls: string[], skipped: string[] = []) => JSON.stringify({ videos: urls.map((url) => ({ url, title: "v" })), skipped });
    expect(whyNotBack({ kind: "compilation", files: [] }, { ...none, videos: videos([YT, DRIVE, "https://drive.google.com/drive/folders/1FoLdErIdAbCdEfGh"]) })).toBeNull();
    expect(whyNotBack({ kind: "compilation", files: [] }, { ...none, videos: videos([YT, "https://vimeo.com/1"]) })).toBe("a video isn't a YouTube or Drive link");
    // A skipped video was never in the preview.
    expect(whyNotBack({ kind: "compilation", files: [] }, { ...none, videos: videos([YT, "https://vimeo.com/1"], ["1"]) })).toBeNull();
    expect(whyNotBack({ kind: "compilation", files: [] }, none)).toBe("its compilation/videos.json couldn't be read");

    const manifest = (recordings: unknown[], skipped: string[] = []) => JSON.stringify({ recordings, skipped });
    expect(whyNotBack({ kind: "drive", files: [] }, { ...none, manifest: manifest([{ id: "1RecOnE", name: "a.mov", size: 10 }]) })).toBeNull();
    const unsized = manifest([{ id: "1RecOnE", name: "a.mov" }]);
    expect(whyNotBack({ kind: "drive", files: [] }, { ...none, manifest: unsized })).toBe("a recording is listed with no size or hash, so Drive's file can't be told from another");
    // Its hash in Edit's originals, or its size as the script's sync kept it, tells it as well.
    const hashed = JSON.stringify([{ source: "sha256:x", key: `edit/originals/sha256/${"a".repeat(64)}/a.mov`, file: "drive/00.mov" }]);
    expect(whyNotBack({ kind: "drive", files: [] }, { ...none, manifest: unsized, shared: hashed })).toBeNull();
    expect(whyNotBack({ kind: "drive", files: [{ name: "drive/00.mov", key: "k", size: 9 }] }, { ...none, manifest: unsized })).toBeNull();
    expect(whyNotBack({ kind: "drive", files: [] }, { ...none, manifest: manifest([{ id: "1RecOnE", name: "a.mov" }], ["1RecOnE"]) })).toBe("every recording was skipped");
  });
});

describe("footage:archiveScripts on D1", () => {
  async function setUp() {
    const d1 = await local();
    const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
    await d1.db.batch([...numbers].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
    const put = async (db: D1, table: string, fields: Record<string, unknown>) => {
      const id = encode(numbers.get(table)!, crypto.getRandomValues(new Uint8Array(16)));
      const { row, problems } = rowOf(table, stringify({ _id: id, _creationTime: NOW - 100 * DAY, ...fields }));
      expect(problems).toEqual([]);
      const { sql, values } = insertOf(table, row);
      await db.prepare(sql).bind(...values).run();
      return id;
    };
    const texts = new Map<string, string>();
    const putScript = async (scriptId: string, kind: string, small: Record<string, string>, over: Record<string, unknown> = {}) => {
      const files = [{ name: "proxy.mp4", key: key(scriptId, "proxy.mp4"), size: 7_000 }, { name: "transcript.json", key: key(scriptId, "transcript.json"), size: 50 }];
      for (const [name, text] of Object.entries(small)) {
        files.push({ name, key: key(scriptId, name), size: text.length });
        texts.set(key(scriptId, name), text);
      }
      await put(d1.db, "writerScripts", {
        scriptId,
        title: `Script ${scriptId}`,
        rev: 4,
        bodyKey: `writer/scripts/${scriptId}/body-4.json`,
        bodySize: 100,
        files,
        summary: { sourceKind: kind, status: "ready" },
        updatedAt: NOW - 20 * DAY,
        updatedBy: "Sphe's Mac",
        changedAt: NOW - 20 * DAY,
        ...over,
      });
    };
    const files: FileStore = {
      text: async (k) => texts.get(k) ?? null,
      delete: async () => {},
      url: async (k) => `https://r2.test/${k}`,
    };
    const ctx: PortCtx = { db: d1.db, now: () => NOW, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "https://relay.test", files };
    const row = async (scriptId: string) =>
      d1.db.prepare('SELECT "rev", "updatedAt", "changedAt", "archived" FROM "writerScripts" WHERE "scriptId" = ?').bind(scriptId).first<{ rev: number; updatedAt: number; changedAt: number; archived: string | null }>();
    const queued = async () => (await d1.db.prepare('SELECT "kind", "target" FROM "cleanup" ORDER BY "target"').all<{ kind: string; target: string }>()).results;
    return { d1, put, putScript, ctx, row, queued, texts };
  }

  const videos = JSON.stringify({ videos: [{ url: YT, title: "One" }, { url: DRIVE, title: "Two" }], skipped: [] });
  const shared = JSON.stringify([{ source: "youtube:dQw4w9WgXcQ", key: "edit/originals/youtube/dQw4w9WgXcQ/v.mp4", file: null }]);

  it("archives an idle compilation and queues only its footage; leaves the rest, and says why", async () => {
    const { d1, put, putScript, ctx, row, queued } = await setUp();
    try {
      await putScript("aa01", "compilation", { "compilation/videos.json": videos, "edit-shared.json": "[]" });
      await putScript("aa02", "youtube", { "edit-shared.json": shared });
      await putScript("aa03", "drive", { "drive/manifest.json": JSON.stringify({ recordings: [{ id: "1RecOnE", name: "a.mov" }] }), "edit-shared.json": "[]" });
      await putScript("aa04", "compilation", { "compilation/videos.json": videos }, { updatedAt: NOW - 3 * DAY });
      await putScript("aa05", "file", {});
      await putScript("aa06", "compilation", { "compilation/videos.json": videos });
      await put(d1.db, "editLocks", { projectId: "writer-aa06", holder: "Mac", token: "t", until: NOW + 60_000 });
      await putScript("aa07", "youtube", { "edit-shared.json": shared });
      await put(d1.db, "editLater", { key: "script:aa07", done: true, at: NOW - 2 * DAY, by: { sub: "s", name: "Sphe" } });

      const dry = (await archiveScripts(ctx, false)) as Record<string, unknown>;
      expect(dry).toMatchObject({ dryRun: true, archived: 2, bytes: 14_000 });
      expect((await row("aa01"))!.archived).toBeNull();
      expect(await queued()).toEqual([]);

      const report = (await archiveScripts(ctx, true)) as Record<string, unknown>;
      expect(report).toMatchObject({
        dryRun: false,
        archived: 2,
        bytes: 14_000,
        byKind: { compilation: { scripts: 1, bytes: 7_000 }, youtube: { scripts: 1, bytes: 7_000 } },
        waiting: {
          "can't tell it would come back: a recording is listed with no size or hash, so Drive's file can't be told from another": 1,
          "touched in the last 15 days": 2,
          "a file from someone's disk": 1,
          "someone has it open": 1,
        },
      });
      const archived = await row("aa01");
      expect(JSON.parse(archived!.archived!)).toEqual({ at: NOW, by: ARCHIVED_BY, freedBytes: 7_000 });
      // Its rev and last save are as they were, so no Mac's next save conflicts; `changedAt` moved, so every Mac hears it.
      expect([archived!.rev, archived!.updatedAt, archived!.changedAt]).toEqual([4, NOW - 20 * DAY, NOW]);
      expect(await queued()).toEqual([
        { kind: "writer-footage", target: key("aa01", "proxy.mp4") },
        { kind: "writer-footage", target: key("aa02", "proxy.mp4") },
      ]);
      // A second run finds nothing more to take.
      expect(await archiveScripts(ctx, true)).toMatchObject({ archived: 0 });
      expect((await queued()).length).toBe(2);
    } finally {
      await d1.dispose();
    }
  }, 60_000);

  it("doesn't archive a script saved while the plan read its files", async () => {
    const { d1, putScript, ctx, row, queued } = await setUp();
    try {
      await putScript("bb01", "youtube", { "edit-shared.json": shared });
      const saving: PortCtx = {
        ...ctx,
        files: {
          ...ctx.files!,
          text: async (k) => {
            await d1.db.prepare('UPDATE "writerScripts" SET "rev" = 5, "updatedAt" = ?, "changedAt" = ? WHERE "scriptId" = ?').bind(NOW, NOW, "bb01").run();
            return ctx.files!.text(k);
          },
        },
      };
      expect(await archiveScripts(saving, true)).toMatchObject({ archived: 0, notArchived: { "changed since": 1 } });
      expect((await row("bb01"))!.archived).toBeNull();
      expect(await queued()).toEqual([]);
    } finally {
      await d1.dispose();
    }
  }, 60_000);

  it("keeps the sweep's archive until a Mac says the footage is back", async () => {
    const { d1, putScript, ctx, row } = await setUp();
    try {
      await putScript("cc01", "youtube", { "edit-shared.json": shared });
      await putScript("cc02", "youtube", { "edit-shared.json": shared }, { archived: { at: NOW - DAY, by: "Sphe", freedBytes: 1 } });
      expect(await archiveScripts(ctx, true)).toMatchObject({ archived: 1 });
      // An Edit from nightly-139 or before says it's back without `back`, after a restore that can't make every preview.
      expect(await answerOf("writer:clearRestore", "mutation", ctx, { scriptId: "cc01" })).toEqual({ status: "success", value: { cleared: true } });
      expect((await row("cc01"))!.archived).not.toBeNull();
      expect(await answerOf("writer:clearRestore", "mutation", ctx, { scriptId: "cc01", back: true })).toEqual({ status: "success", value: { cleared: true } });
      expect((await row("cc01"))!.archived).toBeNull();
      // Repack's archive comes off as before.
      expect(await answerOf("writer:clearRestore", "mutation", ctx, { scriptId: "cc02" })).toEqual({ status: "success", value: { cleared: true } });
      expect((await row("cc02"))!.archived).toBeNull();
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});
