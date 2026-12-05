import { expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";

import type { Project } from "../src/model.ts";
import { Store, UpdateError, deepFreeze, frozenOver, isSubtitled, type CloudHook } from "../src/store.ts";
import { jsonForSerde } from "../src/rust.ts";
import { fixtureHome } from "./helpers/home.ts";

const SETTINGS = { width: 1920, height: 1080, fps: 30 };

function names(dir: string): string[] {
  return fs.existsSync(dir) ? fs.readdirSync(dir) : [];
}

test("nothing_is_lost_quietly", async () => {
  const { home, store, cleanup } = fixtureHome("store-safety");
  try {
    // A file that won't parse is listed with why, not hidden, and left alone.
    const broken = `${home}/projects/p1-1.json`;
    fs.writeFileSync(broken, '{"id": "p1-1", "name": "Old one", "clips": 7}');
    const summary = store.list().find((entry) => entry.id === "p1-1")!;
    expect(summary.name).toBe("Old one");
    expect(summary.problem).toContain("can't be read");
    expect(store.get("p1-1")).toBeNull();
    expect(fs.readFileSync(broken, "utf8")).toBe('{"id": "p1-1", "name": "Old one", "clips": 7}');

    // Saving keeps the previous version (once per interval).
    const live = store.create("kept", SETTINGS);
    const id = live.project.id;
    const renamed = structuredClone(live.project) as Project;
    renamed.name = "renamed";
    await store.replace(id, live.rev, renamed, "test");
    await store.replace(id, null, renamed, "test");
    expect(names(`${home}/projects/history/${id}`).length).toBe(1);

    // Deleting moves it aside, with its chat and its sub-agents' (the fresh-eyes pass's).
    fs.writeFileSync(store.chatPath(id), "{}");
    fs.writeFileSync(store.chatPath(`${id}~review`), "{}");
    expect(store.delete(id)).toBe(true);
    expect(store.get(id)).toBeNull();
    expect(names(`${home}/projects/deleted`).some((name) => name.startsWith(id) && name.endsWith(".json"))).toBe(true);
    expect(fs.existsSync(store.chatPath(`${id}~review`))).toBe(false);
    expect(names(`${home}/projects/deleted`).some((name) => name.startsWith(`${id}~review-`) && name.endsWith(".chat.json"))).toBe(true);
  } finally {
    cleanup();
  }
});

test("stale_writer_gets_a_conflict_and_deleted_projects_stay_deleted", async () => {
  const { store, cleanup } = fixtureHome("store-stale");
  try {
    const original = store.create("test", SETTINGS);
    const id = original.project.id;
    const newer = await store.replace(id, original.rev, structuredClone(original.project) as Project, "test");
    const stale = store.commit(id, original.rev, structuredClone(original.project) as Project, "stale");
    await expect(stale).rejects.toBeInstanceOf(UpdateError);
    await stale.catch((error: UpdateError) => expect(error.kind).toBe("conflict"));
    expect(store.delete(id)).toBe(true);
    const late = store.commit(id, newer.rev, structuredClone(newer.project) as Project, "late");
    await late.catch((error: UpdateError) => expect(error.kind).toBe("not_found"));
    await expect(late).rejects.toBeInstanceOf(UpdateError);
    expect(store.get(id)).toBeNull();
  } finally {
    cleanup();
  }
});

test("simultaneous_project_creation_does_not_overwrite_projects", () => {
  const { store, cleanup } = fixtureHome("store-create");
  try {
    const ids = new Set(Array.from({ length: 100 }, () => store.create("test", SETTINGS).project.id));
    expect(ids.size).toBe(100);
    expect(store.list().length).toBe(100);
  } finally {
    cleanup();
  }
});

test("a new project has the house tracks and saves with them", () => {
  const { home, store, cleanup } = fixtureHome("store-new");
  try {
    const live = store.create("  Mom & Teen  ", SETTINGS);
    expect(live.rev).toBe(1);
    expect(live.project.name).toBe("Mom & Teen");
    expect(live.project.tracks.map((track) => `${track.kind}:${track.id}`)).toEqual([
      "video:v1",
      "video:v2",
      "video:v3",
      "audio:a4",
      "audio:a5",
    ]);
    expect(live.project.next_id).toBe(6);
    expect(store.create("   ", SETTINGS).project.name).toBe("Untitled");
    const saved = fs.readFileSync(`${home}/projects/${live.project.id}.json`, "utf8");
    expect(JSON.parse(saved)).toEqual(JSON.parse(JSON.stringify(live.project)));
    // A fresh store reads it back as rev 1.
    const reopened = Store.open(home);
    expect(reopened.get(live.project.id)?.project.name).toBe("Mom & Teen");
  } finally {
    cleanup();
  }
});

test("update edits a copy, validates, and words its failures", async () => {
  const { store, cleanup } = fixtureHome("store-update");
  try {
    const live = store.create("p", SETTINGS);
    const id = live.project.id;
    const events: unknown[] = [];
    store.subscribe((event) => events.push(event));
    const [next, value] = await store.update(id, "agent", (project) => {
      project.name = "edited";
      return 42;
    });
    expect([next.rev, value, next.project.name]).toEqual([2, 42, "edited"]);
    expect(events).toEqual([{ type: "project", id, rev: 2, origin: "agent", project: next.project }]);
    // The live project is frozen; the update's copy was its own.
    expect(Object.isFrozen(next.project)).toBe(true);
    expect(() => {
      (next.project as Project).name = "changed in place";
    }).toThrow();
    await expect(
      store.update(id, "agent", (project) => {
        project.clips.push({ id: "c1", track: "nowhere", start: 0, duration: 10, color: "blue", fade_in: 0, fade_out: 0, type: "solid", fill: [0, 0, 0, 1], opacity: 1 });
      }),
    ).rejects.toThrow("clip c1 is on unknown track nowhere");
    expect(store.get(id)?.rev).toBe(2);
    await expect(store.update("p0-0", "agent", () => 0)).rejects.toThrow("no project p0-0");
  } finally {
    cleanup();
  }
});

test("the cloud hook is asked before every write and told after", async () => {
  const { store, cleanup } = fixtureHome("store-cloud");
  try {
    const asked: string[] = [];
    let refuse: string | null = null;
    // The next mayWrite waits for this (a lock taken over the network).
    let gate: Promise<void> | null = null;
    const hook: CloudHook = {
      async mayWrite(id) {
        asked.push(`may ${id}`);
        if (refuse !== null) throw new Error(refuse);
        const waiting = gate;
        gate = null;
        if (waiting !== null) await waiting;
      },
      wrote: (id) => asked.push(`wrote ${id}`),
      created: (id) => asked.push(`created ${id}`),
    };
    store.attachCloud(hook);
    const live = store.create("cloud", SETTINGS);
    const id = live.project.id;
    expect(asked).toEqual([`created ${id}`]);
    await store.update(id, "ui", (project) => {
      project.name = "one";
    });
    expect(asked.slice(1)).toEqual([`may ${id}`, `wrote ${id}`]);

    refuse = "Sam is editing this project on kenobi";
    await expect(store.update(id, "ui", () => 0)).rejects.toThrow("Sam is editing this project on kenobi");
    refuse = null;

    // A commit waiting on the lock loses to one that landed meanwhile: the rev is checked again.
    let open = () => {};
    gate = new Promise<void>((resolve) => {
      open = resolve;
    });
    const stale = store.checkout(id)!;
    stale.project.name = "stale";
    const slow = store.commit(id, stale.rev, stale.project, "ui");
    const fast = store.checkout(id)!;
    fast.project.name = "fast";
    await store.commit(id, fast.rev, fast.project, "ui");
    open();
    await expect(slow).rejects.toThrow("revision conflict");
    expect(store.get(id)?.project.name).toBe("fast");

    // An update waits for the lock before it reads, so a save landing
    // meanwhile is built on rather than failing it.
    gate = new Promise<void>((resolve) => {
      open = resolve;
    });
    const update = store.update(id, "agent", (project) => {
      project.name += " + agent";
    });
    const ui = store.checkout(id)!;
    ui.project.name = "ui";
    await store.commit(id, ui.rev, ui.project, "ui");
    open();
    await update;
    expect(store.get(id)?.project.name).toBe("ui + agent");

    // Invalid before refused.
    refuse = "held elsewhere";
    const bad = store.checkout(id)!;
    bad.project.settings.fps = 0;
    const invalid = (await store.commit(id, bad.rev, bad.project, "ui").catch((error: unknown) => error)) as UpdateError;
    expect([invalid.kind, invalid.message]).toEqual(["invalid", "settings width, height and fps must be positive"]);
  } finally {
    cleanup();
  }
});

test("put_from_cloud takes the cloud's copy without asking the hook", () => {
  const { store, cleanup } = fixtureHome("store-put");
  try {
    let asked = 0;
    store.attachCloud({
      async mayWrite() {
        asked += 1;
      },
      wrote() {
        asked += 1;
      },
      created() {},
    });
    const live = store.create("mine", SETTINGS);
    const theirs = structuredClone(live.project) as Project;
    theirs.name = "theirs";
    const taken = store.putFromCloud(theirs, "cloud");
    expect([taken.rev, taken.project.name, asked]).toEqual([2, "theirs", 0]);
    const fresh = structuredClone(live.project) as Project;
    fresh.id = "p9-9";
    expect(store.putFromCloud(fresh, "cloud").rev).toBe(1);
    expect(() => store.putFromCloud({ ...fresh, id: "../x" }, "cloud")).toThrow('not a project id: "../x"');
  } finally {
    cleanup();
  }
});

test("resolve takes the id given, else the open one, else the newest", () => {
  const { store, cleanup } = fixtureHome("store-resolve");
  try {
    expect(() => store.resolve(null)).toThrow("no projects yet; create one in the UI first");
    const a = store.create("a", SETTINGS).project.id;
    expect(store.resolve(undefined)).toBe(a);
    expect(() => store.resolve("p0-0")).toThrow("no project p0-0");
    const b = store.create("b", SETTINGS).project.id;
    store.setActive(a);
    expect(store.resolve("")).toBe(a);
    expect(store.resolve(b)).toBe(b);
  } finally {
    cleanup();
  }
});

test("listing summarises projects without keeping them, and sees a file change", async () => {
  const { home, store, cleanup } = fixtureHome("store-list");
  try {
    const ids: string[] = [];
    for (const name of ["One", "Two", "Three"]) {
      const id = store.create(name, { width: 64, height: 36, fps: 30 }).project.id;
      await store.update(id, "test", (project) => {
        project.media.push({ id: "m1", name: "a.mp4", path: `/footage/${name}.mp4`, kind: "video", duration: 5, width: 64, height: 36, fps: 30, has_audio: true });
      });
      ids.push(id);
    }
    const fresh = Store.open(home);
    const kept = () => (fresh as unknown as { projects: Map<string, unknown> }).projects.size;
    expect(fresh.list().map((summary) => summary.name).sort()).toEqual(["One", "Three", "Two"]);
    expect(kept()).toBe(0);
    expect(fresh.usingMedia("/footage/Two.mp4")).toEqual([ids[1]!]);
    expect(kept()).toBe(0);
    // Saved by another writer: the summary follows the file.
    await store.update(ids[0]!, "test", (project) => void (project.name = "One again"));
    expect(fresh.list().some((summary) => summary.name === "One again")).toBe(true);
    // An open project is summarised from memory.
    fresh.get(ids[2]!);
    expect(kept()).toBe(1);
    expect(fresh.list().length).toBe(3);
  } finally {
    cleanup();
  }
});

test("a file holding another project says so", () => {
  const { home, store, cleanup } = fixtureHome("store-other");
  try {
    const live = store.create("x", SETTINGS);
    fs.writeFileSync(`${home}/projects/p5-5.json`, JSON.stringify(live.project));
    expect(store.list().find((entry) => entry.id === "p5-5")?.problem).toBe(`its file holds project ${live.project.id}`);
    // Chats sit beside projects and are never taken for one.
    fs.writeFileSync(store.chatPath(live.project.id), "[]");
    expect(store.list().map((entry) => entry.id).sort()).toEqual([live.project.id, "p5-5"].sort());
  } finally {
    cleanup();
  }
});

test("a subtitled video is subtitles over footage and nothing else", () => {
  const project = {
    media: [{ id: "m1", name: "a", path: "/a.mp4", kind: "video", duration: 10 }],
    clips: [
      { id: "c1", type: "video", media: "m1" },
      { id: "c2", type: "text", name: "Subtitle · Officer" },
    ],
  } as unknown as Project;
  expect(isSubtitled(project)).toBe(true);
  (project.clips as unknown[]).push({ id: "c3", type: "text", name: "Caption · Officer" });
  expect(isSubtitled(project)).toBe(false);
});

test("a project's summary counts the footage it plays that's gone", async () => {
  const { store, home, cleanup } = fixtureHome("missing-footage");
  try {
    const id = store.create("gone", { width: 1920, height: 1080, fps: 30 }).project.id;
    const here = `${home}/here.mp4`;
    fs.writeFileSync(here, "x");
    await store.update(id, "test", (project) => {
      const track = project.tracks[0]!.id;
      const media = (mid: string, path: string, cloud?: unknown) =>
        ({ id: mid, name: mid, path, kind: "video", duration: 10, width: 1920, height: 1080, fps: 30, has_audio: false, ...(cloud ? { cloud } : {}) }) as never;
      project.media.push(
        media("m1", here),
        media("m2", "/Volumes/Gone/a.mp4"),
        // In the cloud: fetched when it opens, not missing.
        media("m3", "/nowhere/proxy.mp4", { source: "sha256:aa", original: "edit/originals/sha256/aa/a.mp4", proxy: "edit/proxies/sha256/aa.mp4", size: 1 }),
        // Not on the timeline: not counted.
        media("m4", "/Volumes/Gone/b.mp4"),
      );
      project.clips.push(
        ...["m1", "m2", "m3"].map(
          (mid, index) => ({ id: `c${index}`, type: "video", track, start: index * 30, duration: 30, media: mid, source_in: 0, color: "blue" }) as never,
        ),
      );
    });
    const summary = store.list().find((one) => one.id === id)!;
    expect([summary.media_used, summary.missing, summary.remote]).toEqual([3, 1, 1]);
  } finally {
    cleanup();
  }
});

test("deleting a project removes what Edit rendered for it (smoothed footage, maps), keeping its own files", () => {
  const fixture = fixtureHome("delete-renders");
  try {
    const live = fixture.store.createAs("Trial", "bodycam", { width: 1920, height: 1080, fps: 30 });
    const dir = fixture.store.uploadsDir(live.project.id);
    for (const sub of ["smooth", "maps", "voice-over"]) {
      fs.mkdirSync(`${dir}/${sub}`, { recursive: true });
      fs.writeFileSync(`${dir}/${sub}/a.mp4`, "x");
    }
    expect(fixture.store.delete(live.project.id)).toBe(true);
    expect(fs.existsSync(`${dir}/smooth`)).toBe(false);
    expect(fs.existsSync(`${dir}/maps`)).toBe(false);
    expect(fs.existsSync(`${dir}/voice-over/a.mp4`)).toBe(true);
  } finally {
    fixture.cleanup();
  }
});

// Nov 8 audit (2b, 2d): each start began revisions from a random base, so a
// plan the agent made before a restart was refused and a page open across one
// could ignore the server's changes. They go on from the last one now.
test("a project's revisions go on across a restart, and a file changed behind them gets one nobody holds", async () => {
  const { home, store, cleanup } = fixtureHome("rev-restart");
  try {
    const live = store.create("Case", SETTINGS);
    const id = live.project.id;
    const renamed = { ...structuredClone(live.project), name: "Case 2" } as Project;
    const saved = await store.replace(id, live.rev, renamed, "test");
    expect(saved.rev).toBe(2);
    // A restart: the same folder, a new store.
    const again = Store.open(home);
    expect(again.get(id)!.rev).toBe(2);
    const third = await again.replace(id, 2, { ...structuredClone(renamed), name: "Case 3" } as Project, "test");
    expect(third.rev).toBe(3);
    // The file changed without its revision (a crash between the writes, a copy by hand): the next one.
    const path = `${home}/projects/${id}.json`;
    const text = fs.readFileSync(path, "utf8");
    fs.writeFileSync(path, text.replace("Case 3", "Case 4"));
    expect(Store.open(home).get(id)!.rev).toBe(4);
    expect(Store.open(home).get(id)!.rev).toBe(4);
    // A project from before revisions were kept counts from the first.
    fs.rmSync(`${home}/projects/revs/${id}.json`);
    expect(Store.open(home).get(id)!.rev).toBe(again.firstRev);
  } finally {
    cleanup();
  }
});

// JJ, Nov 8: a note to self on an edit, from Home's ⋯, kept with the project and shown in its summaries.
test("a project's note is kept through a save, listed, and gone once cleared", async () => {
  const { store, cleanup } = fixtureHome("store-note");
  try {
    const live = store.create("Cops Discover Horrifying Secret", SETTINGS);
    const id = live.project.id;
    const noted = { ...structuredClone(live.project), note: "goes on Sam's channel" } as Project;
    const saved = await store.replace(id, live.rev, noted, "test");
    expect(store.get(id)!.project.note).toBe("goes on Sam's channel");
    expect(store.list().find((entry) => entry.id === id)!.note).toBe("goes on Sam's channel");
    const { note: _gone, ...cleared } = noted;
    await store.replace(id, saved.rev, cleared as Project, "test");
    expect(store.get(id)!.project.note).toBeUndefined();
    expect(store.list().find((entry) => entry.id === id)!.note).toBeUndefined();
  } finally {
    cleanup();
  }
});

// Dec 5 (#78, #94): each save made every clip a new object, so each diff of two revisions compared all of them by their
// JSON and each revision held was a whole copy. A save now keeps what didn't change as the revision before's own.
test("a save keeps what it didn't change as the revision before's own objects", async () => {
  const { store, cleanup } = fixtureHome("store-shared");
  try {
    const made = store.create("big", SETTINGS);
    const id = made.project.id;
    const track = made.project.tracks.find((one) => one.kind === "video")!.id;
    const first = await store.update(id, "test", (project) => {
      for (let i = 0; i < 3000; i++) project.clips.push({ id: `c${i}`, track, start: i * 10, duration: 5, color: "blue", fade_in: 0, fade_out: 0, type: "solid", fill: [0, 0, 0, 1], opacity: 1 } as Project["clips"][number]);
    });
    const [before] = first;
    const [after] = await store.update(id, "test", (project) => {
      project.clips[1500]!.start = 15001;
    });
    const [old, now] = [before.project, after.project];
    expect(now).not.toBe(old);
    expect(Object.isFrozen(now) && Object.isFrozen(now.clips) && Object.isFrozen(now.clips[1500])).toBe(true);
    // What changed is new; everything else is the revision before's, the lists it didn't touch included.
    expect(now.clips).not.toBe(old.clips);
    expect(now.clips[1500]).not.toBe(old.clips[1500]);
    expect(now.clips[1500]!.start).toBe(15001);
    expect(now.clips.filter((clip, at) => clip === old.clips[at]).length).toBe(2999);
    expect(now.tracks).toBe(old.tracks);
    expect(now.settings).toBe(old.settings);
    // And it's exactly what was saved.
    expect(JSON.stringify(now)).toBe(fs.readFileSync(`${store.home}/projects/${id}.json`, "utf8"));
    // A change of nothing still makes a project of its own (its revision's), its lists shared.
    const [same] = await store.update(id, "test", () => {});
    expect(same.project).not.toBe(now);
    expect(same.project.clips).toBe(now.clips);
  } finally {
    cleanup();
  }
});

test("frozenOver shares by value and key order, keeps -0, and never shares what differs", () => {
  const was = deepFreeze({ a: [{ id: "x", v: 1 }, { id: "y", v: [1, 2] }], b: { c: 0, d: "t" }, e: [1, 2, 3] });
  const now = frozenOver(was, JSON.parse('{"a":[{"id":"y","v":[1,2]},{"id":"x","v":1},{"id":"z","v":2}],"b":{"d":"t","c":-0},"e":[1,2,3]}'));
  expect(now.a[0]).toBe(was.a[1]);
  expect(now.a[1]).toBe(was.a[0]);
  expect(Object.isFrozen(now.a[2])).toBe(true);
  // Keys in another order (or -0 for 0) aren't the same object: what's saved is what's kept.
  expect(now.b).not.toBe(was.b);
  expect(Object.is(now.b.c, -0)).toBe(true);
  expect(Object.keys(now.b)).toEqual(["d", "c"]);
  expect(now.e).toBe(was.e);
  const proto = frozenOver(deepFreeze({ m: {} as Record<string, unknown> }), JSON.parse('{"m":{"__proto__":{"k":1}}}'));
  expect(Object.getPrototypeOf(proto.m)).toBe(Object.prototype);
  expect(Object.hasOwn(proto.m, "__proto__")).toBe(true);
});

// #26: the native checks of a live revision each wrote the whole project out again on the server's thread.
test("a saved revision is written out for the addon once", async () => {
  const { store, cleanup } = fixtureHome("store-json-once");
  try {
    const made = store.create("json", SETTINGS);
    const [live] = await store.update(made.project.id, "test", (project) => {
      project.name = "once";
    });
    const first = jsonForSerde(live.project);
    expect(jsonForSerde(live.project)).toBe(first);
    const stringify = spyOn(JSON, "stringify");
    try {
      for (let i = 0; i < 10; i++) jsonForSerde(live.project);
      expect(stringify).not.toHaveBeenCalled();
    } finally {
      stringify.mockRestore();
    }
    // A copy (to change) is written out as it is now.
    const copy = structuredClone(live.project) as Project;
    copy.name = "changed";
    expect(jsonForSerde(copy)).toContain('"name":"changed"');
  } finally {
    cleanup();
  }
});
