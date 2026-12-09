// The exports sheet from afar (Edit iOS through its tunnel, Dec 9): each export says whether its file is here and the
// review version made from it, any listed export streams with ranges by its project's address, a cloud copy is found
// by the path its record names, review notes say whether they're resolved, and a change to the list is said live.
import { expect, test } from "bun:test";
import * as fs from "node:fs";
import * as nodePath from "node:path";

import { exportsChanged } from "../src/exports.ts";
import { respond } from "../src/http/server.ts";
import * as reviews from "../src/reviews.ts";
import { buildRouter } from "../src/routes.ts";
import { fixtureHome } from "./helpers/home.ts";

test("an export's file by its project's address, with ranges; its record says on_disk and version; a delete is heard", async () => {
  const { app, store, cleanup } = fixtureHome("exports-remote");
  const home = app.store.home;
  const id = store.create("remote", { width: 1920, height: 1080, fps: 30 }).project.id;
  const here = nodePath.join(home, "exports", "remote v2.mp4");
  const gone = nodePath.join(home, "exports", "remote v1.mp4");
  fs.mkdirSync(nodePath.dirname(here), { recursive: true });
  fs.writeFileSync(here, "0123456789");
  const record = (path: string, name: string, extra = {}) => ({ path, name, finished_ms: 1, seconds: 1, bytes: 10, frames: 30, whole: true, format: "h264", ...extra });
  fs.writeFileSync(nodePath.join(home, "exports.json"), JSON.stringify({ [id]: [record(gone, "remote v1.mp4", { cloudKey: "edit/reviews/r1/v1.mp4" }), record(here, "remote v2.mp4")] }));
  fs.writeFileSync(nodePath.join(home, "reviews.json"), JSON.stringify({ cursor: 0, notes: {}, shared: { [id]: { reviewId: "r1", url: "https://review", versions: [{ n: 3, timeline: "t", path: here, fps: 30, durationMs: 1000, clips: [] }] } } }));
  const heard: string[] = [];
  const before = exportsChanged.hear;
  exportsChanged.hear = (one) => heard.push(one);
  const router = buildRouter();
  const ask = async (method: string, path: string, headers: Record<string, string> = {}, body?: unknown) => {
    const answer = (await respond(app, router, new Request(`http://127.0.0.1${path}`, { method, headers: { host: "127.0.0.1", ...headers, ...(body === undefined ? {} : { "content-type": "application/json" }) }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), null))!;
    return answer;
  };
  try {
    const listed = (await (await ask("GET", `/api/projects/${id}/exports`)).json()) as { name: string; on_disk: boolean; version: number | null }[];
    expect(listed.map((one) => [one.name, one.on_disk, one.version])).toEqual([["remote v2.mp4", true, 3], ["remote v1.mp4", false, null]]);
    // Streamed by ranges, as AVPlayer reads it.
    const part = await ask("GET", `/api/projects/${id}/exports/file?path=${encodeURIComponent(here)}`, { range: "bytes=2-5" });
    expect(part.status).toBe(206);
    expect(await part.text()).toBe("2345");
    // Not one of its exports: refused, whatever the path.
    expect((await ask("GET", `/api/projects/${id}/exports/file?path=${encodeURIComponent(nodePath.join(home, "exports.json"))}`)).status).toBe(404);
    // The download route takes any listed export now, not only this session's.
    expect((await ask("GET", `/api/exports/file?path=${encodeURIComponent(here)}`)).status).toBe(200);
    // Deleted: the list says so, and the sheet hears it.
    const after = (await (await ask("POST", `/api/projects/${id}/exports/delete`, {}, { path: here })).json()) as unknown[];
    expect(after.length).toBe(1);
    expect(heard).toEqual([id]);
  } finally {
    exportsChanged.hear = before;
    cleanup();
  }
});

test("a review's notes say whether each is resolved", () => {
  const { app, store, cleanup } = fixtureHome("exports-notes");
  try {
    const id = store.create("notes", { width: 1920, height: 1080, fps: 30 }).project.id;
    const note = (n: string, status: string) => ({ id: n, project: id, version: 1, ms: 0, endMs: null, text: n, author: "JJ", status, parentId: null, createdAt: 1, updatedAt: 1 });
    fs.writeFileSync(nodePath.join(app.store.home, "reviews.json"), JSON.stringify({ cursor: 0, shared: {}, notes: { a: note("a", "open"), b: note("b", "done") } }));
    const view = reviews.view(app, id) as { notes: { id: string; resolved: boolean }[] };
    expect(view.notes.map((one) => [one.id, one.resolved])).toEqual([["a", false], ["b", true]]);
  } finally {
    cleanup();
  }
});
