import { afterEach, describe, expect, it, vi } from "vitest";
import { RECOVERY_CHECKS, rotated } from "../../../relay/src/db/ports/footage-plan";
import { recoveryCheck } from "../../../relay/src/recovery_sources";

vi.mock("../../../relay/src/docs", () => ({ docsToken: async () => "test-token" }));
const saved = Date.parse("2026-12-10");
const env = { YOUTUBE_API_KEY: "test" } as Parameters<typeof recoveryCheck>[0];
const drive = { id: "1DriveFile123", size: "999", sha256Checksum: "b".repeat(64), modifiedTime: "2026-12-01T12:01:00Z", trashed: false, capabilities: { canDownload: true } };
const partial = { status: 206, headers: { "content-range": "bytes 0-0/999", "content-length": "1" } };
const video = { id: "aBcDeFgHiJk", status: { uploadStatus: "processed", privacyStatus: "unlisted" }, contentDetails: {} };

afterEach(() => vi.unstubAllGlobals());

describe("verifying recovery before removing a cloud copy", () => {
  it("probes a Drive download once per file, with the size and save date of each owner", async () => {
    const request = vi.fn().mockResolvedValueOnce(Response.json(drive)).mockResolvedValueOnce(new Response("x", partial));
    vi.stubGlobal("fetch", request);
    const can = recoveryCheck(env);
    expect(await can("drive:" + drive.id, 999, saved)).toBe(true);
    expect(await can("drive:" + drive.id, 999, saved, drive.sha256Checksum)).toBe(true);
    expect(await can("drive:" + drive.id, 999, saved, "a".repeat(64))).toBe(false);
    expect(await can("drive:" + drive.id, 1000, saved)).toBe(false);
    expect(await can("drive:" + drive.id, 999, Date.parse("2026-11-30"))).toBe(false);
    expect(await can("drive:" + drive.id + "#3-10", undefined, saved)).toBe(true);
    expect(request).toHaveBeenCalledTimes(2);
    expect(request).toHaveBeenCalledWith(expect.stringContaining("www.googleapis.com/drive/v3/files/" + drive.id), expect.objectContaining({ headers: { authorization: "Bearer test-token" } }));
    expect(request).toHaveBeenCalledWith(expect.stringContaining("&alt=media"), expect.objectContaining({ headers: { authorization: "Bearer test-token", range: "bytes=0-0" } }));
  });

  it("keeps the R2 copy if the download fails, changes size, ignores the range or returns no bytes", async () => {
    for (const sample of [
      new Response(null, { status: 403 }),
      new Response("x", { status: 206, headers: { ...partial.headers, "content-range": "bytes 0-0/1000" } }),
      new Response("entire movie"),
      new Response(null, partial),
    ]) {
      vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce(Response.json(drive)).mockResolvedValueOnce(sample));
      expect(await recoveryCheck(env)("drive:" + drive.id, 999, saved)).toBe(false);
    }
  });

  it("leaves deleted, replaced, inaccessible and uncertain files in place", async () => {
    for (const invalid of [{ trashed: true }, { id: "other" }, { capabilities: { canDownload: false } }, { modifiedTime: "" }, { size: 0 }]) {
      vi.stubGlobal("fetch", async () => Response.json({ ...drive, ...invalid }));
      expect(await recoveryCheck(env)("drive:" + drive.id, undefined, saved)).toBe(false);
    }
    const request = vi.fn().mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce(new Response(null, { status: 429 }));
    vi.stubGlobal("fetch", request);
    const can = recoveryCheck(env);
    expect(await can("drive:" + drive.id, 999, saved)).toBe(false);
    expect(await can("youtube:" + video.id, undefined, saved)).toBe(false);
    for (const bad of ["post:abc", "drive:../token", "youtube:" + video.id + ":other", "drive:" + drive.id + "#oops"]) {
      expect(await can(bad, undefined, saved)).toBe(false);
    }
    expect(request).toHaveBeenCalledTimes(2);
  });

  it("reaches every source over a few nights, however many before it can't be fetched", async () => {
    const day = 86_400_000;
    const sources = Array.from({ length: 1_200 }, (_, i) => `drive:unavailable${String(i).padStart(4, "0")}`);
    const asked = new Set<string>();
    vi.stubGlobal("fetch", async (url: string) => {
      asked.add(`drive:${new URL(url).pathname.split("/").at(-1)}`);
      return new Response(null, { status: 404 });
    });
    for (let night = 0; night < 3; night++) {
      const can = recoveryCheck(env);
      const before = asked.size;
      for (const source of rotated(sources, (one) => one, saved + night * day)) await can(source, undefined, saved);
      expect(asked.size - before).toBeLessThanOrEqual(RECOVERY_CHECKS);
    }
    expect(asked.size).toBe(sources.length);
    // Excerpts of one source count once and stay together. A list that fits keeps its order.
    expect(rotated(["a#1", "b", "a#2", "c"], (one) => one.split("#")[0]!, day, 1)).toEqual(["b", "c", "a#1", "a#2"]);
    expect(rotated(["b", "a"], (one) => one, day)).toEqual(["b", "a"]);
  });

  it("requires a processed, unrestricted YouTube video and a configured account", async () => {
    const request = vi.fn(async () => Response.json({ items: [video] }));
    vi.stubGlobal("fetch", request);
    expect(await recoveryCheck({} as typeof env)("youtube:" + video.id, undefined, saved)).toBe(false);
    expect(request).not.toHaveBeenCalled();
    expect(await recoveryCheck(env)("youtube:" + video.id, undefined, saved)).toBe(true);
    for (const invalid of [{ id: "other" }, { status: { ...video.status, privacyStatus: "private" } }, { contentDetails: { regionRestriction: {} } }, { contentDetails: { contentRating: { ytRating: "ytAgeRestricted" } } }]) {
      vi.stubGlobal("fetch", async () => Response.json({ items: [{ ...video, ...invalid }] }));
      expect(await recoveryCheck(env)("youtube:" + video.id, undefined, saved)).toBe(false);
    }
  });
});
