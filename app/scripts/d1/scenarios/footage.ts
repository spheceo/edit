import { type Outcome, scenario } from "./runner";
import { DAY, SPHE, START } from "./fixtures/work";

/**
 * The footage sweep (ports/footage.ts, footage-plan.ts): footage:state,
 * footage:registry, footage:clear, footageSweep:run and footage:sweep, as the
 * relay's daily cron calls it. Projects Done and untouched 30 days clear the
 * footage only they use: two Done projects sharing a file clear it together;
 * a file another project still uses, an idea, a note or a live script names
 * is kept (and why); one locked, one touched lately and one never Done aren't
 * due; a pieced proxy goes as a folder; nothing is cleared while a live
 * script's edit-shared.json wasn't sent. Then the sweep again (nothing left),
 * and footage:clear refusing a plan that's no longer true (a new rev, a lease
 * taken, a project gone): all or none.
 *
 * `held` and a script's `refs` are compared as sets: they're read from each
 * row's JSON, whose field order is the store's own.
 */

const media = (id: string, source: string, original: string, proxy: string, size: number, extra: Record<string, unknown> = {}) => ({ id, name: `${id}.mp4`, kind: "video", cloud: { source, original, proxy, size }, ...extra });
const bodyOf = (list: unknown[]) => ({ text: JSON.stringify({ media: list }), contentType: "application/json" });

const DRIVE = media("m1", "drive:aaaaaaaa", "edit/originals/drive/aaaaaaaa.mp4", "edit/proxies/drive/aaaaaaaa.mp4", 100);
const EXCERPT = media("m1x", "drive:aaaaaaaa#10-20", "edit/originals/drive/aaaaaaaa_10-20.mp4", "edit/proxies/drive/aaaaaaaa_10-20.mp4", 7);
const YOUTUBE = media("m2", "youtube:yt111111", "edit/originals/youtube/yt111111.mp4", "edit/pieces/v3/youtube/yt111111/proxy.mp4", 50);
const LOCAL = media("m3", "sha256:localhash1", "edit/originals/sha256/localhash1.mov", "edit/proxies/sha256/localhash1.mp4", 30);
const IDEA_HELD = media("m4", "drive:heldbyidea0", "edit/originals/drive/heldbyidea0.mp4", "edit/proxies/drive/heldbyidea0.mp4", 10);
const SCRIPT_HELD = media("m5", "drive:heldbyscript1", "edit/originals/drive/heldbyscript1.mp4", "edit/proxies/drive/heldbyscript1.mp4", 11);
const NOTE_HELD = media("m6", "youtube:notedvideo1", "edit/originals/youtube/notedvideo1.mp4", "edit/proxies/youtube/notedvideo1.mp4", 12);
const ACTIVE_SHARED = media("m7", "drive:sharedactive", "edit/originals/drive/sharedactive.mp4", "edit/proxies/drive/sharedactive.mp4", 13);
const RENDER = media("r1", "render:abc", "edit/renders/abc.mp4", "edit/renders/abc.mp4", 99);
const OTHER = media("m8", "dropbox:somefile1", "edit/originals/dropbox/somefile1.mp4", "edit/proxies/dropbox/somefile1.mp4", 14);

const project = (projectId: string, updatedAgo: number, extra: Record<string, unknown> = {}) => ({
  projectId,
  name: `Project ${projectId}`,
  rev: 4,
  body: `$file:${projectId}`,
  bodySize: 100,
  updatedAt: START - updatedAgo,
  updatedBy: "Sphe's Mac",
  summary: { style: "bodycam" },
  ...extra,
});
const done = (projectId: string, ago: number) => ({ key: `edit:${projectId}`, done: true, at: START - ago, by: { sub: "", name: "Edit" } });

/** Sorts what's read from rows' JSON (`held`, a script's `refs`), whose order is each store's field order. */
function sets(outcome: Outcome): Outcome {
  const value = (outcome as { value?: { held?: [string, string][]; scripts?: { refs: string[] }[] } }).value;
  if (value === null || typeof value !== "object" || !Array.isArray(value.held)) return outcome;
  return { value: { ...value, held: [...value.held].sort((a, b) => a[0].localeCompare(b[0])), scripts: value.scripts?.map((one) => ({ ...one, refs: [...one.refs].sort() })) } };
}

/** The plan the sweep would send, for footage:clear called by hand. */
const planned = (projectId: string, rev: number, lastActive: number) => ({ projectId, rev, lastActive, media: [], targets: [`edit/originals/drive/${projectId}xx.mp4`], sources: [], freedBytes: 1 });

export default scenario({
  name: "footage",
  tables: ["editProjects", "editMedia", "cleanup"],
  start: START,
  mask: sets,
  files: {
    "p-done1": bodyOf([DRIVE, EXCERPT, YOUTUBE, LOCAL, IDEA_HELD, SCRIPT_HELD, NOTE_HELD, RENDER, OTHER]),
    "p-done2": bodyOf([DRIVE, ACTIVE_SHARED]),
    "p-active": bodyOf([ACTIVE_SHARED]),
    "p-locked": bodyOf([media("m9", "drive:lockedonly", "edit/originals/drive/lockedonly.mp4", "edit/proxies/drive/lockedonly.mp4", 15)]),
    "p-recent": bodyOf([media("m10", "drive:recentonly", "edit/originals/drive/recentonly.mp4", "edit/proxies/drive/recentonly.mp4", 16)]),
  },
  seed: {
    editProjects: [project("p-done1", 45 * DAY, { openedAt: START - 41 * DAY }), project("p-done2", 60 * DAY), project("p-active", 50 * DAY), project("p-locked", 45 * DAY), project("p-recent", 5 * DAY)],
    editLater: [done("p-done1", 40 * DAY), done("p-done2", 35 * DAY), done("p-locked", 40 * DAY), done("p-recent", 40 * DAY), { key: "script:s-old", done: true, at: START - 40 * DAY, by: { sub: "", name: "Edit" } }],
    editLocks: [{ projectId: "p-locked", holder: "Jay's Mac", token: "t".repeat(48), until: START + 60_000 }],
    editMedia: [
      { source: "drive:aaaaaaaa", name: "Bodycam.mp4", originalKey: "edit/originals/drive/aaaaaaaa.mp4", originalReady: true, proxyKey: "edit/proxies/drive/aaaaaaaa.mp4", proxyReady: true, size: 100, createdAt: START - 90 * DAY, updatedAt: START - 90 * DAY },
      { source: "youtube:yt111111", name: "Clip.mp4", originalKey: "edit/originals/youtube/yt111111.mp4", originalReady: true, proxyKey: "edit/pieces/v3/youtube/yt111111/proxy.mp4", proxyReady: true, size: 50, createdAt: START - 90 * DAY, updatedAt: START - 90 * DAY },
    ],
    writerScripts: [
      { scriptId: "s-live", title: "Live script", rev: 2, bodyKey: "writer/scripts/s-live.json", bodySize: 5, files: [{ name: "edit-shared.json", key: "writer/scripts/s-live/edit-shared.json", size: 40 }], summary: {}, updatedAt: START - DAY, updatedBy: "jj" },
      { scriptId: "s-old", title: "Old script", rev: 2, bodyKey: "writer/scripts/s-old.json", bodySize: 5, files: [], summary: { note: "drive:sharedactive" }, updatedAt: START - 50 * DAY, updatedBy: "jj" },
    ],
    ideas: [{ ideaId: "i1", workspace: "interrogation", rev: 1, body: { links: ["https://drive.google.com/file/d/heldbyidea0/view"], ref: "drive:heldbyidea0" }, summary: {}, updatedAt: START - DAY, updatedBy: "ideas" }],
    editNotes: [{ projectId: "p-other", text: "use youtube:notedvideo1 here", frame: 1, fps: 30, status: "queued", at: START - DAY, updatedAt: START - DAY, by: { sub: "", name: "Edit" } }],
    cleanup: [{ kind: "edit-footage", target: "edit/originals/drive/aaaaaaaa.mp4", attempts: 0, lastError: null, nextAt: START - DAY, createdAt: START - DAY }],
  },
  steps: [
    /* 1 */ { as: null, call: "footage:state", kind: "query", internal: true },
    /* 2 */ { as: null, call: "footage:registry", kind: "query", internal: true, args: { sources: ["drive:aaaaaaaa", "drive:nothere0", "youtube:yt111111"] } },
    /* 3 */ { as: null, call: "footage:sweep", kind: "action", args: { writerShared: [] }, note: "a live script's edit-shared.json not sent: a dry run" },
    /* 4 */ { as: SPHE, call: "footage:sweep", kind: "action", args: { writerShared: [] }, note: "a person isn't an argument it takes" },
    /* 5 */ { as: null, call: "footage:sweep", kind: "action", args: { writerShared: [{ scriptId: "s-live", text: '{"clips":["drive:heldbyscript1"]}' }] } },
    /* 6 */ { as: null, call: "footage:sweep", kind: "action", args: { writerShared: [{ scriptId: "s-live", text: '{"clips":["drive:heldbyscript1"]}' }] }, note: "again, its answer lost: nothing left to clear" },
    /* 7 */ { as: null, call: "footage:clear", internal: true, args: { projects: [planned("p-recent", 3, START - 5 * DAY)] }, note: "a plan on an old rev" },
    /* 8 */ { as: null, call: "footage:clear", internal: true, args: { projects: [planned("p-locked", 4, START - 40 * DAY)] }, note: "someone holds it" },
    /* 9 */ { as: null, call: "footage:clear", internal: true, args: { projects: [planned("p-gone", 1, 0)] }, note: "not in the cloud" },
    /* 10 */ { as: null, call: "footage:clear", internal: true, args: { projects: [{ projectId: "p-active" }] }, note: "a plan missing its fields" },
    /* 11 */ { as: null, call: "footageSweep:run", kind: "action", internal: true, args: { writerShared: [{ scriptId: "s-live", text: "{}" }] }, wait: 2 * 60_000, note: "the lease ran out, but the script was sent bare: the locked project's footage goes" },
    /* 12 */ { as: null, call: "footage:state", kind: "query", internal: true },
  ],
});
