// Idle scripts archived beside the footage sweep (relay db/ports/script-archive.ts, script-archive-plan.ts): a script
// past its inactivity window with all recordings available has its footage queued for deletion, its row marked
// archived, and the archive stays until a Mac says the footage is back.

import { describe, expect, it } from "vitest";

import { stringify } from "../../../relay/src/db/cjson";
import type { D1 } from "../../../relay/src/db/d1";
import { encode } from "../../../relay/src/db/ids";
import { local } from "../../../relay/src/db/local";
import type { FileStore, PortCtx } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { archiveScripts } from "../../../relay/src/db/ports/script-archive";
import { ARCHIVED_BY, footageOf, SCRIPT_CLEANUP_KIND, scriptFootageTarget, whyNotBack, whyNotYet, type ArchiveScript } from "../../../relay/src/db/ports/script-archive-plan";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";
import { SCRIPT_KEYS, SCRIPT_LOCK_PREFIX, SCRIPTS_TABLE } from "../../../relay/src/script_names";

const NOW = 1_800_000_000_000;
const DAY = 86_400_000;
const YT = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
const DRIVE = "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view";

const key = (id: string, name: string) => `${SCRIPT_KEYS}scripts/${id}/files/u-1/${name}`;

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
  durationMs: 60_000,
  missing: [],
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
      { name: "body.mp4", key: `${SCRIPT_KEYS}scripts/abc1/body.mp4`, size: 1 },
    ];
    expect(footageOf({ scriptId: "abc1", files }).map((file) => file.name)).toEqual(["proxy.mp4", "pieces/00.mp4", "exact/stretch.m4a"]);
    expect(scriptFootageTarget(`${SCRIPT_KEYS}scripts/abc1/files/u-1/proxy.mp4`)).toBe(true);
    expect(scriptFootageTarget(`${SCRIPT_KEYS}scripts/abc1/files/u-1/transcript.json`)).toBe(false);
    expect(scriptFootageTarget(`${SCRIPT_KEYS}scripts/abc1/files/../../x/proxy.mp4`)).toBe(false);
    expect(scriptFootageTarget(`${SCRIPT_KEYS}scripts/abc1/files/`)).toBe(false);
    expect(scriptFootageTarget(`${SCRIPT_KEYS}scripts/abc1/proxy.mp4`)).toBe(false);
    expect(scriptFootageTarget("edit/originals/sha256/x/proxy.mp4")).toBe(false);
    expect(scriptFootageTarget(`${SCRIPT_KEYS}scripts/abc1/files/u-1/proxy.mp4`, "abc2")).toBe(false);
  });

  it("archives only what it can tell will come back the same", () => {
    const none = { shared: null, manifest: null, videos: null };
    const shared = JSON.stringify([{ source: "youtube:dQw4w9WgXcQ", key: "edit/originals/youtube/dQw4w9WgXcQ/v.mp4", file: null }]);
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "youtube", files: [] }, { ...none, shared })).toBeNull();
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "youtube", files: [] }, { ...none, shared: "[]" })).toBe("it names no YouTube video");
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "youtube", files: [] }, none)).toBe("its edit-shared.json couldn't be read");

    const videos = (urls: string[], skipped: string[] = []) => JSON.stringify({ videos: urls.map((url) => ({ url, title: "v" })), skipped });
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: [] }, { ...none, videos: videos([YT, DRIVE]) })).toBeNull();
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: [] }, { ...none, videos: videos([YT, DRIVE, "https://drive.google.com/drive/folders/1FoLdErIdAbCdEfGh"]) })).toContain("Drive folder");
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: [] }, { ...none, videos: videos([YT, "https://vimeo.com/1"]) })).toBe("a video isn't a YouTube or Drive link");
    // A skipped video was never in the preview.
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: [] }, { ...none, videos: videos([YT, "https://vimeo.com/1"], ["1"]) })).toBeNull();
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: [] }, none)).toBe("its compilation/videos.json couldn't be read");

    const manifest = (recordings: unknown[], skipped: string[] = []) => JSON.stringify({ recordings, skipped });
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "drive", files: [] }, { ...none, manifest: manifest([{ id: "1RecOnE", name: "a.mov", size: 10 }]) })).toBeNull();
    const unsized = manifest([{ id: "1RecOnE", name: "a.mov" }]);
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "drive", files: [] }, { ...none, manifest: unsized })).toBe("a recording is listed with no size or hash, so Drive's file can't be told from another");
    // Its hash in Edit's originals, or its size as the script's sync kept it, tells it as well.
    const hashed = JSON.stringify([{ source: "sha256:x", key: `edit/originals/sha256/${"a".repeat(64)}/a.mov`, file: "drive/00.mov" }]);
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "drive", files: [] }, { ...none, manifest: unsized, shared: hashed })).toBeNull();
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "drive", files: [{ name: "drive/00.mov", key: "k", size: 9 }] }, { ...none, manifest: unsized })).toBeNull();
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "drive", files: [] }, { ...none, manifest: manifest([{ id: "1RecOnE", name: "a.mov" }], ["1RecOnE"]) })).toBe("every recording was skipped");
  });

  it("leaves out what failed, as Edit's preview does, and needs a length", () => {
    const none = { shared: null, manifest: null, videos: null };
    const videos = JSON.stringify({ videos: [{ url: "https://vimeo.com/1" }, { url: YT }, { url: "https://vimeo.com/2" }], skipped: [], missing: ["2"] });
    // The first failed (the script's `missing`), the third failed too (the list's): neither is in the preview.
    expect(whyNotBack({ scriptId: "abc1", missing: ["0"], kind: "compilation", files: [] }, { ...none, videos })).toBeNull();
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: [] }, { ...none, videos })).toBe("a video isn't a YouTube or Drive link");
    const manifest = JSON.stringify({ recordings: [{ id: "1RecOnE", name: "a.mov", size: 10 }, { id: "1RecTwO", name: "b.mov" }], chosen: ["1RecOnE"] });
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "drive", files: [] }, { ...none, manifest })).toBeNull();
    expect(whyNotYet(script({ durationMs: 0 }), NOW)).toBe("no length to check it by");
  });

  it("refuses footage Edit wouldn't fetch again, and takes what it makes from the preview", () => {
    const none = { shared: null, manifest: null, videos: null };
    const files = (...names: string[]) => names.map((name) => ({ name, key: key("abc1", name), size: 1 }));
    const videos = JSON.stringify({ videos: [{ url: DRIVE }, { url: "https://vimeo.com/1" }], skipped: ["1"] });
    const made = files("proxy.mp4", "exact/0-1/stretch.m4a", "exact/joined-ab/transcript.ogg", "pieces/x.partial.mp4", "transcript/part-1/audio.ogg", "original.f1.mp4.part");
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: made }, { ...none, videos })).toBeNull();
    // A single video's kept copy comes back by its link; one whose link Edit can't fetch, or a file it doesn't know, doesn't.
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: files("compilation/00.mp4") }, { ...none, videos })).toBeNull();
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "compilation", files: files("compilation/01.mp4") }, { ...none, videos })).toBe("compilation/01.mp4 isn't a file Edit fetches again");
    const shared = JSON.stringify([{ source: "youtube:dQw4w9WgXcQ", key: "k", file: null }]);
    expect(whyNotBack({ scriptId: "abc1", missing: [], kind: "youtube", files: files("video.mp4") }, { ...none, shared })).toBe("video.mp4 isn't a file Edit fetches again");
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
      await put(d1.db, SCRIPTS_TABLE, {
        scriptId,
        title: `Script ${scriptId}`,
        rev: 4,
        bodyKey: `${SCRIPT_KEYS}scripts/${scriptId}/body-4.json`,
        bodySize: 100,
        files,
        summary: { sourceKind: kind, status: "ready", durationMs: 60_000 },
        updatedAt: NOW - 20 * DAY,
        updatedBy: "Sphe's Mac",
        changedAt: NOW - 20 * DAY,
        ...over,
      });
    };
    const gone = new Set<string>();
    const read: string[] = [];
    const files: FileStore = {
      text: async (k) => {
        read.push(k);
        return texts.get(k) ?? null;
      },
      delete: async () => {},
      url: async (k) => `https://r2.test/${k}`,
      exists: async (k) => !gone.has(k),
      canRestore: async () => true,
    };
    const ctx: PortCtx = { db: d1.db, now: () => NOW, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "https://relay.test", files };
    const row = async (scriptId: string) =>
      d1.db.prepare(`SELECT "rev", "updatedAt", "changedAt", "archived" FROM "${SCRIPTS_TABLE}" WHERE "scriptId" = ?`).bind(scriptId).first<{ rev: number; updatedAt: number; changedAt: number; archived: string | null }>();
    const queued = async () => (await d1.db.prepare('SELECT "kind", "target" FROM "cleanup" ORDER BY "target"').all<{ kind: string; target: string }>()).results;
    return { d1, put, putScript, ctx, row, queued, texts, gone, read };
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
      await put(d1.db, "editLocks", { projectId: `${SCRIPT_LOCK_PREFIX}aa06`, holder: "Mac", token: "t", until: NOW + 60_000 });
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
          "touched in the last 15 days": 1,
          "touched in the last 9 days": 1,
          "a file from someone's disk": 1,
          "someone has it open": 1,
        },
      });
      const archived = await row("aa01");
      expect(JSON.parse(archived!.archived!)).toEqual({ at: NOW, by: ARCHIVED_BY, freedBytes: 7_000 });
      // Its rev and last save are as they were, so no Mac's next save conflicts; `changedAt` moved, so every Mac hears it.
      expect([archived!.rev, archived!.updatedAt, archived!.changedAt]).toEqual([4, NOW - 20 * DAY, NOW]);
      expect(await queued()).toEqual([
        { kind: SCRIPT_CLEANUP_KIND, target: key("aa01", "proxy.mp4") },
        { kind: SCRIPT_CLEANUP_KIND, target: key("aa02", "proxy.mp4") },
      ]);
      // A second run finds nothing more to take.
      expect(await archiveScripts(ctx, true)).toMatchObject({ archived: 0 });
      expect((await queued()).length).toBe(2);
    } finally {
      await d1.dispose();
    }
  }, 60_000);

  it("doesn't free footage R2 no longer holds, and doesn't read a script again until it changes", async () => {
    const { d1, putScript, ctx, row, queued, gone, read } = await setUp();
    try {
      // A Mac went on without its footage; its push dropping the dead key hasn't landed.
      await putScript("dd01", "youtube", { "edit-shared.json": shared });
      gone.add(key("dd01", "proxy.mp4"));
      await putScript("dd02", "drive", { "drive/manifest.json": JSON.stringify({ recordings: [{ id: "1RecOnE", name: "a.mov" }] }), "edit-shared.json": "[]" });
      const first = await archiveScripts(ctx, true);
      expect(first).toMatchObject({
        archived: 0,
        waiting: {
          "its footage is gone from the cloud already": 1,
          "can't tell it would come back: a recording is listed with no size or hash, so Drive's file can't be told from another": 1,
        },
      });
      expect((first.cost as { d1: number; r2: number; statements: number }).r2).toBe(read.length + 1);
      expect((first.cost as { d1: number }).d1).toBeGreaterThan(0);
      expect((await row("dd01"))!.archived).toBeNull();
      expect(await queued()).toEqual([]);
      expect(first.known.map((one) => one.scriptId).sort()).toEqual(["dd01", "dd02"]);

      // The next night: nothing read again, the same reasons said.
      const reads = read.length;
      const second = await archiveScripts(ctx, true, first.known);
      expect(read.length).toBe(reads);
      expect(second).toMatchObject({ archived: 0, notReadAgain: 2, waiting: first.waiting });
      // Once it changes (its push landed, or a save), it's read again.
      await d1.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET "changedAt" = ? WHERE "scriptId" = ?`).bind(NOW - 16 * DAY, "dd02").run();
      await archiveScripts(ctx, true, second.known);
      expect(read.length).toBeGreaterThan(reads);
    } finally {
      await d1.dispose();
    }
  }, 60_000);

  it("settles a visited script after nine days, restarts on reopen, and retries unconfirmed sources", async () => {
    const { d1, putScript, ctx, queued, row } = await setUp();
    try {
      await putScript("ff01", "youtube", { "edit-shared.json": shared });
      const mark = (at: number) => answerOf("edit:markActivity", "mutation", ctx, { key: "script:ff01", event: "open", at, caller: { sub: "owner", perms: ["use"], admin: true } });
      expect(await mark(NOW - 9 * DAY)).toMatchObject({ status: "success", value: { recorded: true } });
      expect(await archiveScripts({ ...ctx, now: () => NOW - 1 })).toMatchObject({ archived: 0 });
      const offline = await archiveScripts({ ...ctx, files: { ...ctx.files!, canRestore: async () => false } });
      expect(offline).toMatchObject({ archived: 0, known: [], waiting: { "source availability not confirmed": 1 } });
      const during = await archiveScripts({ ...ctx, files: { ...ctx.files!, canRestore: async () => {
        await mark(NOW);
        return true;
      } } });
      expect(during).toMatchObject({ archived: 0, notArchived: { "changed since": 1 } });
      expect((await row("ff01"))!.archived).toBeNull();
      expect(await queued()).toEqual([]);
      expect(await archiveScripts({ ...ctx, now: () => NOW + 9 * DAY })).toMatchObject({ archived: 1 });
      expect(await queued()).toHaveLength(1);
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
            await d1.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET "rev" = 5, "updatedAt" = ?, "changedAt" = ? WHERE "scriptId" = ?`).bind(NOW, NOW, "bb01").run();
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
      expect(await answerOf("scripts:clearRestore", "mutation", ctx, { scriptId: "cc01" })).toEqual({ status: "success", value: { cleared: true } });
      expect((await row("cc01"))!.archived).not.toBeNull();
      expect(await answerOf("scripts:clearRestore", "mutation", ctx, { scriptId: "cc01", back: true })).toEqual({ status: "success", value: { cleared: true } });
      expect((await row("cc01"))!.archived).toBeNull();
      // Repack's archive comes off as before.
      expect(await answerOf("scripts:clearRestore", "mutation", ctx, { scriptId: "cc02" })).toEqual({ status: "success", value: { cleared: true } });
      expect((await row("cc02"))!.archived).toBeNull();
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});
