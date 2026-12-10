import { expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";
import * as nodePath from "node:path";

import { agentCap, takeSlot } from "../src/agent_slots.ts";
import * as firstPrompt from "../src/first_prompt.ts";
import type { ScriptJob } from "../src/model.ts";
import { agentsHere, answer, feedbackOf, inFlightAll, noteProject, questionsOf, reviewProject, stateOf } from "../src/project_state.ts";
import { shortId } from "../src/short_id.ts";
import { check } from "../src/waits.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

const SIZE = { width: 1920, height: 1080, fps: 30 };
const LINK = "https://feedback.spheceo.com/r/abcdefghijklmnop1234";

type Mutable = { agents: unknown; scripts: unknown };

/** An agent panel standing in: these projects' turns run (each since `since`), the rest don't. */
function agentsRunning(running: string[], since = Date.now() - 60_000, sent: string[] = []) {
  return {
    runningProjects: () => running,
    chat: (project: string) => ({ running: running.includes(project), entries: running.includes(project) ? [{ kind: "user", at: since }] : [], queue: [] }),
    send: async (project: string) => void sent.push(project),
  };
}

test("an import's questions are the footage it couldn't fetch, each with an id that stays, and answers are checked before anything's done", async () => {
  const { app, cleanup } = fixtureHome("state-questions");
  const id = app.store.createAs("Airport", "bodycam", SIZE).project.id;
  await app.store.update(id, "test", (project) => {
    project.script = {
      source: "https://docs.google.com/document/d/x",
      blocks: [
        { kind: "footage", url: "https://drive.google.com/file/d/abc/view", file: "abc", start: 0, end: 10, label: "cam 2", notes: [] },
        { kind: "footage", url: "https://drive.google.com/file/d/def/view", file: "def", start: 0, end: 10, label: "cam 1", notes: [] },
      ],
    } as never;
  });
  let job: ScriptJob = { state: "waiting", files: [{ file: "abc", name: "cam 2", bytes: 0, state: "failed", error: "Google said 404", why: "person" }, { file: "def", bytes: 10, state: "done" }] };
  (app as unknown as Mutable).scripts = { get: () => job, working: () => false, running: () => false };
  try {
    const asked = questionsOf(app, app.store.get(id)!.project);
    expect(asked).toEqual([
      {
        id: shortId("abc"),
        kind: "footage",
        file: "abc",
        asks: "“cam 2” couldn't be fetched (Google said 404): is there another link for it, or should the edit go on without it?",
        answers: "another link (a Drive file or YouTube video of the same recording), or skip (its parts laid out as black cards)",
      },
    ]);
    // Asked the same each time: the same id.
    expect(questionsOf(app, app.store.get(id)!.project)[0]!.id).toBe(asked[0]!.id);
    await expect(answer(app, id, "zzzzz", "skip")).rejects.toThrow(`No question zzzzz here: ${asked[0]!.id}.`);
    await expect(answer(app, id, asked[0]!.id, "maybe later")).rejects.toThrow("Answer with another link");
    // A stopped import asks to be tried again; only "retry" answers it.
    job = { state: "failed", error: "the encoder stopped", files: [] };
    expect(questionsOf(app, app.store.get(id)!.project)).toEqual([{ id: "import", kind: "import", asks: "The import stopped: the encoder stopped.", answers: "retry" }]);
    await expect(answer(app, id, "import", "no")).rejects.toThrow("Answer retry");
    // Done, nothing missing: nothing asked.
    job = { state: "done", files: [] };
    expect(questionsOf(app, app.store.get(id)!.project)).toEqual([]);
    await expect(answer(app, id, "import", "retry")).rejects.toThrow("Nothing is asked of this project now.");
  } finally {
    cleanup();
  }
});

test("a project's state says its import, its agent's turn and how long it's run, and edit status lists only the projects with something going on", async () => {
  const { app, cleanup } = fixtureHome("state-flight");
  const busy = app.store.createAs("Busy", "bodycam", SIZE).project.id;
  const quiet = app.store.createAs("Quiet", "bodycam", SIZE).project.id;
  const importing = app.store.createAs("Importing", "bodycam", SIZE).project.id;
  const since = Date.now() - 90_000;
  (app as unknown as Mutable).agents = agentsRunning([busy], since);
  const jobs: Record<string, ScriptJob> = { [importing]: { state: "downloading", files: [{ file: "a", bytes: 50, total: 100, state: "downloading" }, { file: "b", bytes: 10, state: "done" }] } };
  (app as unknown as Mutable).scripts = { get: (id: string) => jobs[id] ?? null, working: () => true, running: () => true };
  try {
    const state = (await stateOf(app, busy, null))!;
    // No fraction or time left for a turn (#44): how long it has run.
    expect(state.agent).toEqual({ running: true, since, line: "working · 1 min so far", queued: 0, budget: null, first: null });
    expect(state.import).toBeNull();
    expect((await stateOf(app, importing, null))!.import).toEqual({ state: "downloading", done: 1, total: 2, line: "fetching footage: 1 of 2 files in, 50% of the rest" });
    const flight = await inFlightAll(app);
    expect(flight.map((one) => one.name).sort()).toEqual(["Busy", "Importing"]);
    expect(flight.some((one) => one.id === quiet)).toBe(false);
    expect(await stateOf(app, "p0-0", null)).toBeNull();
  } finally {
    cleanup();
  }
});


test("a project's render line uses the effects' shared rendered state, and one rendering never hides one stranded (#149)", async () => {
  const { app, cleanup } = fixtureHome("state-renders-shared");
  const id = app.store.createAs("Graphics", "bodycam", SIZE).project.id;
  const effects = await import("../src/effects.ts");
  const states = spyOn(effects, "renderStates").mockReturnValue([
    { name: "intro", fresh: false, state: "rendering (4 of 90 frames drawn)" },
    { name: "map", fresh: false, state: null },
  ]);
  const rendering = spyOn(effects, "renderingLine").mockReturnValue("rendering the intro effect · 4 of 90 frames");
  try {
    const state = (await stateOf(app, id, null))!;
    expect(state.renders).toBe(`rendering the intro effect · 4 of 90 frames; 1 graphic not rendered (edit render ${shortId(id)} starts it)`);
    states.mockReturnValue([{ name: "intro", fresh: false, state: "rendering (4 of 90 frames drawn)" }, { name: "map", fresh: true, state: null }]);
    expect((await stateOf(app, id, null))!.renders).toBe("rendering the intro effect · 4 of 90 frames");
  } finally {
    states.mockRestore();
    rendering.mockRestore();
    cleanup();
  }
});

test("a new project's first message waits for a free agent slot when this machine runs its most, and edit agents says so", async () => {
  const { app, cleanup } = fixtureHome("state-agents");
  const cap = agentCap();
  const running = Array.from({ length: cap }, (_, at) => app.store.createAs(`Running ${at}`, "bodycam", SIZE).project.id);
  const next = app.store.createAs("Next", "bodycam", SIZE).project.id;
  const sent: string[] = [];
  const now = [...running];
  (app as unknown as Mutable).agents = agentsRunning(now, Date.now() - 1000, sent);
  (app as unknown as Mutable).scripts = { get: () => ({ state: "done", files: [] }), working: () => false, running: () => false };
  try {
    firstPrompt.give(app, next, "Start the editing workflow.");
    await firstPrompt.sendReady(app);
    expect(sent).toEqual([]);
    const here = agentsHere(app);
    expect(here.cap).toBe(cap);
    expect(here.running.map((one) => one.name)).toEqual(running.map((_, at) => `Running ${at}`));
    expect(here.waiting).toHaveLength(1);
    expect(here.waiting[0]!.name).toBe("Next");
    expect(here.waiting[0]!.why).toContain(`${cap} agent turn${cap === 1 ? "" : "s"} running here`);
    expect((await stateOf(app, next, null))!.waiting).toEqual([`its first message waits for an agent slot: ${here.waiting[0]!.why}`]);
    // One ends: it goes.
    now.pop();
    await firstPrompt.sendReady(app);
    expect(sent).toEqual([next]);
    expect(agentsHere(app).waiting).toEqual([]);
  } finally {
    cleanup();
  }
});

test("a first message never takes the last agent slot the farm's task has just taken, and goes once that slot is let go", async () => {
  const { app, cleanup } = fixtureHome("state-agents-taken");
  const cap = agentCap();
  const running = Array.from({ length: cap - 1 }, (_, at) => app.store.createAs(`Running ${at}`, "bodycam", SIZE).project.id);
  const farmed = app.store.createAs("Farmed", "bodycam", SIZE).project.id;
  const next = app.store.createAs("Next", "bodycam", SIZE).project.id;
  const sent: string[] = [];
  (app as unknown as Mutable).agents = agentsRunning(running, Date.now() - 1000, sent);
  (app as unknown as Mutable).scripts = { get: () => ({ state: "done", files: [] }), working: () => false, running: () => false };
  try {
    // The farm's agent task took the last slot and is starting its turn (not running yet).
    const slot = takeSlot(app, farmed);
    expect("release" in slot).toBe(true);
    firstPrompt.give(app, next, "Start the editing workflow.");
    await firstPrompt.sendReady(app);
    expect(sent).toEqual([]);
    // Its start failed: the slot is let go, and the first message goes.
    (slot as { release(): void }).release();
    await firstPrompt.sendReady(app);
    expect(sent).toEqual([next]);
  } finally {
    cleanup();
  }
});

test("a review link is its project's, and its notes read with their time now, the footage there and their replies, nothing taken", async () => {
  const { app, home, cleanup } = fixtureHome("state-review");
  const id = app.store.createAs("Interrogation", "bodycam", SIZE).project.id;
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m1", name: "Dave bodycam.mp4", path: "/tmp/dave.mp4", kind: "video", duration: 60 }));
    project.clips.push(clip({ id: "c1", type: "video", track: project.tracks[0]!.id, start: 0, duration: 900, media: "m1", source_in: 0 }));
  });
  const note = (fields: Record<string, unknown>) => ({ reviewId: "r1", project: id, version: 1, endMs: null, status: "open", parentId: null, createdAt: 1, updatedAt: 1, author: "Marc", ...fields });
  fs.writeFileSync(
    nodePath.join(home, "reviews.json"),
    JSON.stringify({
      cursor: 0,
      shared: { [id]: { reviewId: "r1", url: LINK, versions: [] } },
      notes: {
        n1aaaaaa: note({ id: "n1aaaaaa", ms: 14_000, text: "Cut the pause here" }),
        n2bbbbbb: note({ id: "n2bbbbbb", ms: null, text: "Louder music overall", fix: { clips: [], ranges: [], summary: "music up 3 dB", at: 2 } }),
        n3cccccc: note({ id: "n3cccccc", ms: 14_000, text: "agreed", parentId: "n1aaaaaa", author: "JJ" }),
        // Done on the review, with a stopped turn's reason still on it (#41): done, not left open.
        n4dddddd: note({ id: "n4dddddd", ms: null, text: "More visuals here", status: "done", fix: { clips: [], ranges: [], summary: "added the map", at: 3 }, unfixed: "Edit's agent didn't get to this note" }),
        n5eeeeee: note({ id: "n5eeeeee", ms: null, text: "Swap the take", unfixed: "the reviewer must choose" }),
      },
      // What a note said before it was marked done again (#112).
      earlier: { n4dddddd: [{ summary: "added a photo", at: 2 }] },
    }),
  );
  try {
    expect(await reviewProject(app, LINK)).toEqual({ id, name: "Interrogation" });
    await expect(reviewProject(app, "https://feedback.spheceo.com/r/zzzzzzzzzzzzzzzzzzzz")).rejects.toThrow("No project of Edit's has that review link");
    await expect(reviewProject(app, "https://example.com/r/x")).rejects.toThrow("That isn't a review link");
    expect(await feedbackOf(app, id)).toEqual([
      { id: "n1aaaaaa", on: "review", at: 14, clip: "Dave bodycam.mp4", author: "Marc", text: "Cut the pause here", status: "open", replies: [{ author: "JJ", text: "agreed" }], fix: null, earlier: [] },
      { id: "n2bbbbbb", on: "review", at: null, clip: null, author: "Marc", text: "Louder music overall", status: "fixed here, not shared yet", replies: [], fix: "music up 3 dB", earlier: [] },
      { id: "n4dddddd", on: "review", at: null, clip: null, author: "Marc", text: "More visuals here", status: "done", replies: [], fix: "added the map", earlier: [{ summary: "added a photo", at: 2 }] },
      { id: "n5eeeeee", on: "review", at: null, clip: null, author: "Marc", text: "Swap the take", status: "left open: the reviewer must choose", replies: [], fix: null, earlier: [] },
    ]);
    // A note's project by its id, or a start of it.
    expect(noteProject(app, "[n1aaaaaa]")).toEqual({ id, note: "n1aaaaaa" });
    expect(noteProject(app, "n2bbbb")).toEqual({ id, note: "n2bbbbbb" });
    expect(() => noteProject(app, "zz")).toThrow("No review note zz is known here");
  } finally {
    cleanup();
  }
});

test("edit wait import (edit new --wait) ends when the import is in, or at once with what it asks", async () => {
  const { app, cleanup } = fixtureHome("state-wait-import");
  const id = app.store.createAs("Airport", "bodycam", SIZE).project.id;
  let job: ScriptJob | null = { state: "downloading", files: [{ file: "abc", bytes: 0, state: "downloading" }, { file: "def", bytes: 0, state: "done" }] };
  (app as unknown as Mutable).scripts = { get: () => job, working: () => true, running: () => true };
  const spec = { what: "import" as const, project: id, since: Date.now() };
  try {
    expect(await check(app, spec)).toMatchObject({ state: "pending", line: "fetching footage: 1 of 2 files in" });
    job = { state: "waiting", files: [{ file: "abc", name: "cam 2", bytes: 0, state: "failed", error: "404" }] };
    const asked = await check(app, spec);
    expect(asked.state).toBe("failed");
    expect(asked.line).toBe(`it asks: “cam 2” couldn't be fetched (404): is there another link for it, or should the edit go on without it? (edit answer ${shortId(id)} ${shortId("abc")} <another link (a Drive file or YouTube video of the same recording), or skip (its parts laid out as black cards)>)`);
    job = { state: "done", files: [{ file: "abc", bytes: 1, state: "done" }] };
    expect(await check(app, spec)).toEqual({ state: "done", line: "imported: 1 file in and laid out" });
    expect(await check(app, { ...spec, project: "p0-0" })).toEqual({ state: "none", line: "it isn't on this machine" });
  } finally {
    cleanup();
  }
});
