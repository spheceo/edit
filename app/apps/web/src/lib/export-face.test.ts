import { describe, expect, it } from "vitest";

import { activityLine, folderDetail, shareChip, shareStatus, shownPath, type FaceJob } from "./export-face";

const job = (over: Partial<FaceJob>): FaceJob => ({ name: "Republican Chairman", state: "running", progress: 0, ...over });

describe("the exports card", () => {
  it("has no activity line for a queued script share", () => {
    expect(activityLine(job({ kind: "script", state: "queued", waiting: "waiting for the encoder (this Mac has one)" }))).toBeNull();
  });
});

describe("the exports folder", () => {
  it("says where exports go, and that a folder still has to be picked", () => {
    expect(folderDetail(true, "~/Movies/Edit")).toBe("Exports go to ~/Movies/Edit.");
    expect(folderDetail(false, "~/Movies/Edit")).toBe("Not chosen yet. Exports go to ~/Movies/Edit until you pick a folder.");
  });
});

describe("the share chip", () => {
  it("stays Sharing until the export names a stage", () => {
    expect(shareChip("exporting")).toBe("Sharing");
    expect(shareChip("cancelling")).toBe("Cancelling…");
    expect(shareChip("waiting for smooth playback's render to finish")).toBe("Waiting for smooth playback's render to finish");
    expect(shareChip("cutting the footage, 40 of 225")).toBe("Cutting the footage, 40 of 225");
    expect(shareChip("exporting 20%")).toBe("Exporting 20%");
  });
});

describe("the Share dialog's line", () => {
  const base = { exportState: null, sharing: null, share: null, linked: true, stopped: false };

  it("never says Up on the link when only the export is done: the share's own line shows until it's published", () => {
    const exported = { state: "done", progress: 1 };
    expect(shareStatus({ ...base, exportState: exported, sharing: "uploading 40%", share: { state: "running" } })).toEqual({ kind: "progress", text: "Uploading 40%…" });
    // The export done and the server's share still running (between polls the line may be briefly absent): not up yet.
    expect(shareStatus({ ...base, exportState: exported, share: { state: "running" } }).kind).toBe("none");
    expect(shareStatus({ ...base, exportState: exported, share: { state: "done" } })).toEqual({ kind: "up" });
  });

  it("an Export's end is the end: its file, never what an earlier share left", () => {
    const only = { ...base, only: true };
    const exported = { state: "done", progress: 1, path: "/Users/jj/Movies/Edit/Cops Realize.mp4" };
    // The link's last share is done, and this isn't one: "Up on the link" would be a lie about this file.
    expect(shareStatus({ ...only, exportState: exported, share: { state: "done" } })).toEqual({ kind: "saved", path: "/Users/jj/Movies/Edit/Cops Realize.mp4" });
    expect(shareStatus({ ...only, exportState: { state: "running", progress: 0.4 }, share: { state: "failed", error: "an old share's" } })).toEqual({ kind: "progress", text: "Exporting… 40%" });
    expect(shareStatus({ ...only, exportState: { state: "failed", progress: 0, error: "no room" }, share: { state: "done" } })).toEqual({ kind: "export-failed", error: "no room" });
    expect(shareStatus({ ...only, exportState: { state: "cancelled", progress: 0 }, share: { state: "done" } })).toEqual({ kind: "cancelled" });
    // A share begun since says its own line.
    expect(shareStatus({ ...only, exportState: exported, sharing: "uploading 10%" })).toEqual({ kind: "progress", text: "Uploading 10%…" });
  });

  it("shows where an Export went with the home folder as ~", () => {
    expect(shownPath("/Users/jj/Movies/Edit/Cops Realize.mp4", "/Users/jj")).toBe("~/Movies/Edit/Cops Realize.mp4");
    expect(shownPath("/Volumes/Work/Cops Realize.mp4", "/Users/jj")).toBe("/Volumes/Work/Cops Realize.mp4");
    expect(shownPath("/Users/jjx/a.mp4", "/Users/jj")).toBe("/Users/jjx/a.mp4");
    expect(shownPath("/Users/jj/a.mp4", null)).toBe("/Users/jj/a.mp4");
  });

  it("says why a share failed after its export, from the server", () => {
    expect(shareStatus({ ...base, exportState: { state: "done", progress: 1 }, share: { state: "failed", error: "the review copy came out wrong" } })).toEqual({ kind: "share-failed", error: "the review copy came out wrong" });
  });

  it("shows the export's progress first, then the share's", () => {
    expect(shareStatus({ ...base, exportState: { state: "running", progress: 0.25 }, sharing: "exporting" })).toEqual({ kind: "progress", text: "Exporting… 25%" });
    expect(shareStatus({ ...base, exportState: { state: "queued", progress: 0, waiting: "waiting for the encoder" } })).toEqual({ kind: "progress", text: "Export queued · waiting for the encoder" });
    expect(shareStatus({ ...base, sharing: "publishing" })).toEqual({ kind: "progress", text: "Publishing…" });
  });

  it("says a cancel and an export's failure", () => {
    expect(shareStatus({ ...base, stopped: true })).toEqual({ kind: "cancelled" });
    expect(shareStatus({ ...base, exportState: { state: "failed", progress: 0, error: "Native encoder stalled" } })).toEqual({ kind: "export-failed", error: "Native encoder stalled" });
  });
});
