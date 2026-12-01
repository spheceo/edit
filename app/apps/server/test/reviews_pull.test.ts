// pull_feedback: the team asks in the chat ("implement the new feedback") and
// the agent pulls the review's open notes from Repack itself (Sphe, Nov 2).

import { afterAll, beforeAll, expect, test } from "bun:test";

import * as fs from "node:fs";

import * as machine from "../src/machine.ts";
import { callers, IN_APP, type Caller } from "../src/mcp/registry.ts";
import { dispatch, whoOf, type Who } from "../src/mcp/index.ts";
import { agentCalls } from "../src/store.ts";
import * as reviewGuard from "../src/review_guard.ts";
import * as reviews from "../src/reviews.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  reviews.followEveryForTests(20);
});

afterAll(() => {
  reviews.followEveryForTests(5_000);
  reviewGuard.resetForTests();
  restore();
  mock.stop();
});

type Call = { path: string; args: Record<string, unknown> };

function convex(answers: Record<string, (args: Record<string, unknown>) => unknown>): Call[] {
  const calls: Call[] = [];
  mock.on("POST", "/v1/cloud/convex", (request) => {
    const { path, args } = request.json<{ path: string; args: Record<string, unknown> }>();
    calls.push({ path, args });
    const answer = answers[path];
    return Response.json({ status: "success", value: answer ? answer(args) : null });
  });
  return calls;
}

test("pulls the open notes, claims them by hand, hands them over as a review turn, and shares nothing when nothing changed", async () => {
  const { app, home, cleanup } = fixtureHome("pull-feedback");
  const live = app.store.createAs("Judge", "courtroom", { width: 1920, height: 1080, fps: 30 });
  const id = live.project.id;
  // The agent's turn is running: it's the turn that called the tool.
  let running = true;
  (app as unknown as { agents: unknown }).agents = { chat: () => ({ running }), send: async () => {} };
  try {
    fs.writeFileSync(`${home}/reviews.json`, JSON.stringify({ cursor: 0, notes: {}, shared: { [id]: { reviewId: "r1", url: "https://feedback.test/r/x", versions: [{ n: 1, timeline: "t", path: "/nowhere.mp4", fps: 30, durationMs: 10_000, clips: [] }] } } }));
    const note = (noteId: string, extra: Record<string, unknown> = {}) => ({ noteId, reviewId: "r1", sourceId: id, parentId: null, anchor: { kind: "time", ms: 1000 }, status: "open", fromApp: false, version: 1, author: "Marc", text: "Why this music?", createdAt: 1, updatedAt: 1, ...extra });
    const calls = convex({
      "reviews:changes": () => ({ notes: [note("n1"), note("n2", { status: "done", text: "old" }), note("n3", { intent: "fyi", text: "love it" })], cursor: 1, more: false }),
      "reviews:open": () => [{ sourceId: id, reviewId: "r1", approved: null }],
      "reviews:claim": (args) => ({ claimed: args.noteIds }),
    });
    const message = await reviews.pullFeedback(app, id);
    expect(message).toContain("[n1]");
    expect(message).toContain("Why this music?");
    expect(message).not.toContain("[n2]");
    expect(message).not.toContain("[n3]");
    expect(message).toContain("don't export or share it yourself");
    expect(message.startsWith("(Edit, automatically)")).toBe(false);
    const claim = calls.find((call) => call.path === "reviews:claim");
    expect(claim?.args).toMatchObject({ noteIds: ["n1"], manual: true, machine: machine.id() });
    // Guests' words are in the turn now: it edits this video only.
    expect(reviewGuard.inReviewTurn(id)).toBe(true);
    expect(reviewGuard.refusal(id, "search_web", null)).not.toBeNull();
    // A second pull while this one runs is refused.
    expect(await reviews.pullFeedback(app, id).catch((error: Error) => error.message)).toContain("being fixed already");
    await reviews.unfixed(app, id, "n1", "a question: answered in the chat");
    // Left with why on the review: one status, its short reason and the details, never a reply as well.
    expect(calls.filter((call) => call.path === "reviews:status").map((call) => call.args)).toEqual([
      { noteId: "n1", state: "left", reason: "a question: answered in the chat", details: "a question: answered in the chat", attemptAt: expect.any(Number) },
    ]);
    expect(calls.some((call) => call.path === "reviews:reply")).toBe(false);
    running = false;
    // The follow ends (nothing changed): the next pull may go, and finds nothing new.
    const end = Date.now() + 5_000;
    let again = "";
    while (Date.now() < end) {
      again = await reviews.pullFeedback(app, id).catch((error: Error) => error.message);
      if (!again.includes("being fixed already")) break;
      await Bun.sleep(30);
    }
    expect(again).toContain("No open notes to fix");
    expect(again).toContain("again: true");
    expect(calls.some((call) => call.path === "reviews:publish" || call.path === "reviews:fixProgress")).toBe(false);
  } finally {
    cleanup();
  }
});

// A note that came in during a pulled fix was claimed by hand and sent to the
// agent when the turn ended (Nov 2). Nothing is queued up to be fixed by itself
// now (Sphe, Nov 21: "We must go into the edits app and ask the agents to pull
// the feedback"): it waits, in Home's count, for the next pull, which takes it.
test("a note that came in during a pulled fix isn't sent to the agent by itself: the next pull takes it", async () => {
  const { app, home, cleanup } = fixtureHome("pull-late-note");
  const live = app.store.createAs("Judge", "courtroom", { width: 1920, height: 1080, fps: 30 });
  const id = live.project.id;
  let running = true;
  let sends = 0;
  (app as unknown as { agents: unknown }).agents = { chat: () => ({ running }), send: async () => void sends++ };
  try {
    fs.writeFileSync(`${home}/reviews.json`, JSON.stringify({ cursor: 0, notes: {}, shared: { [id]: { reviewId: "r1", url: "https://feedback.test/r/x", versions: [{ n: 1, timeline: "t", path: "/nowhere.mp4", fps: 30, durationMs: 10_000, clips: [] }] } } }));
    const note = (noteId: string) => ({ noteId, reviewId: "r1", sourceId: id, parentId: null, anchor: { kind: "time", ms: 1000 }, status: "open", fromApp: false, version: 1, author: "Marc", text: `note ${noteId}`, createdAt: 1, updatedAt: 1 });
    let heard = [note("n1")];
    const calls = convex({
      "reviews:changes": () => ({ notes: heard, cursor: 1, more: false }),
      "reviews:open": () => [{ sourceId: id, reviewId: "r1", approved: null }],
      "reviews:claim": (args) => ({ claimed: args.noteIds }),
    });
    await reviews.pullFeedback(app, id);
    // A reviewer's note lands while the agent works.
    heard = [note("n4")];
    await reviews.poll(app);
    await reviews.unfixed(app, id, "n1", "answered");
    running = false;
    // The follow ends before the fixture goes: the next pull may go.
    const end = Date.now() + 15_000;
    let again = "";
    while (Date.now() < end) {
      again = await reviews.pullFeedback(app, id).catch((error: Error) => error.message);
      if (!again.includes("being fixed already")) break;
      await Bun.sleep(20);
    }
    // Nothing was sent after the turn; n4 was claimed only by the next pull, by hand, and handed over in its answer.
    expect(sends).toBe(0);
    const claims = calls.filter((call) => call.path === "reviews:claim").map((call) => call.args.noteIds);
    expect(claims).toEqual([["n1"], ["n4"]]);
    expect(again).toContain("[n4]");
    await reviews.unfixed(app, id, "n4", "answered");
    await reviews.settledForTests();
  } finally {
    cleanup();
  }
}, 60_000);

test("a project never shared for review has nothing to pull", async () => {
  const { app, cleanup } = fixtureHome("pull-unshared");
  const live = app.store.createAs("Judge", "courtroom", { width: 1920, height: 1080, fps: 30 });
  try {
    convex({});
    expect(await reviews.pullFeedback(app, live.project.id).catch((error: Error) => error.message)).toContain("hasn't been shared for review");
  } finally {
    cleanup();
  }
});

// Sphe, Nov 6: JJ's reviews were shared from Mathias's Mac; on Sphe's they
// couldn't be pulled ("This project hasn't been shared for review").
test("a review shared from another Mac is taken in from the cloud and pulled here", async () => {
  const { app, home, cleanup } = fixtureHome("pull-other-mac");
  const live = app.store.createAs("Cops Realize", "interrogation", { width: 1920, height: 1080, fps: 30 });
  const id = live.project.id;
  let running = true;
  (app as unknown as { agents: unknown }).agents = { chat: () => ({ running }), send: async () => {} };
  try {
    const note = { noteId: "n1", reviewId: "r9", sourceId: id, parentId: null, anchor: { kind: "time", ms: 45_000 }, status: "open", fromApp: false, version: 2, author: "JJ", text: "audio in both ears", createdAt: 1, updatedAt: 1 };
    convex({
      "reviews:changes": () => ({ notes: [note], cursor: 1, more: false }),
      "reviews:open": () => [{ sourceId: id, reviewId: "r9", url: "https://feedback.test/r/other", approved: null }],
      "reviews:get": () => ({ versions: [
        { n: 1, meta: { timeline: "t1", fps: 30, durationMs: 60_000, clipMap: [["c1", 0, 900]] } },
        { n: 2, meta: { timeline: "t2", fps: 30, durationMs: 61_000, clipMap: [["c1", 0, 930]] } },
      ] }),
      "reviews:claim": (args) => ({ claimed: args.noteIds }),
    });
    const message = await reviews.pullFeedback(app, id);
    expect(message).toContain("[n1]");
    expect(message).toContain("audio in both ears");
    const shared = reviews.read(home).shared[id];
    expect(shared).toMatchObject({ reviewId: "r9", url: "https://feedback.test/r/other" });
    expect(shared?.versions.map((one) => [one.n, one.timeline, one.path, one.clips.length])).toEqual([[1, "t1", "", 1], [2, "t2", "", 1]]);
    // v2 has a comment: the fix goes up as v3.
    expect(reviews.shareReplacesLatest(shared!.versions.length, reviews.onLatest(home, id).length)).toBe(false);
    await reviews.unfixed(app, id, "n1", "answered");
    running = false;
    const end = Date.now() + 5_000;
    while (Date.now() < end && (await reviews.pullFeedback(app, id).catch((error: Error) => error.message)).includes("being fixed already")) await Bun.sleep(20);
  } finally {
    cleanup();
  }
});

// Dec 1, #28 and #33: an outside MCP client pulled the notes, and Edit started
// its own $75 turn on them while the client was still reading; edit_history
// called both agents "you"; and the client's first feedback_done was credited
// with the whole round, Edit's agent's work in it.
test("an outside client's pull starts nothing, peek takes nothing, Edit's agent at work is said, history tells them apart, and each note's fix is its own", async () => {
  const { app, home, cleanup } = fixtureHome("pull-outside");
  const id = app.store.create("Cops", { width: 1920, height: 1080, fps: 30 }).project.id;
  const solid = (clip: string, start: number) => ({ id: clip, type: "solid", track: "v1", start, duration: 30, fill: [0, 0, 0, 1], opacity: 1, color: "blue", fade_in: 0, fade_out: 0 }) as never;
  await app.store.update(id, "test", (project) => void project.clips.push(solid("c1", 0), solid("c2", 300), solid("c3", 600)));
  let running = false;
  const sent: string[] = [];
  const said: string[] = [];
  const turn = () => ({ running, entries: [{ kind: "user", text: "(Edit, background) the removal finished", at: Date.parse("2026-12-01T21:04:02Z"), by: "edit" }] });
  (app as unknown as { agents: unknown }).agents = { chat: turn, turn, send: async (_project: string, text: string) => void sent.push(text), note: (_project: string, text: string) => void said.push(text) };
  try {
    fs.writeFileSync(`${home}/reviews.json`, JSON.stringify({ cursor: 0, notes: {}, shared: { [id]: { reviewId: "r1", url: "https://feedback.test/r/x", versions: [{ n: 1, timeline: "t", path: "/nowhere.mp4", fps: 30, durationMs: 10_000, clips: [] }] } } }));
    const note = (noteId: string, text: string) => ({ noteId, reviewId: "r1", sourceId: id, parentId: null, anchor: { kind: "time", ms: 1000 }, status: "open", fromApp: false, version: 1, author: "Marc", text, createdAt: 1, updatedAt: 1 });
    const calls = convex({
      "reviews:changes": () => ({ notes: [note("n1", "cut too early"), note("n2", "louder music")], cursor: 1, more: false }),
      "reviews:open": () => [{ sourceId: id, reviewId: "r1", approved: null }],
      "reviews:claim": (args) => ({ claimed: args.noteIds }),
    });
    // The client says who it is; its later calls carry its session.
    const greeting = whoOf(null, null);
    await dispatch(app, { id: 1, method: "initialize", params: { clientInfo: { name: "codex" } } }, null, undefined, greeting);
    const outside = whoOf(null, greeting.session);
    expect(outside.caller).toEqual({ inApp: false, key: "codex" });
    expect(whoOf("edit", greeting.session).caller.inApp).toBe(true);
    const tool = async (name: string, args: Record<string, unknown>, who: Who | null = outside) => {
      const reply = (await (who === null ? dispatch(app, { id: 2, method: "tools/call", params: { name, arguments: args } }, id) : dispatch(app, { id: 2, method: "tools/call", params: { name, arguments: { project_id: id, ...args } } }, null, undefined, who))) as { result: { content: { text: string }[]; isError: boolean } };
      if (reply.result.isError) throw new Error(reply.result.content[0]!.text);
      return reply.result.content.map((one) => one.text);
    };
    // A peek reads them and takes nothing.
    const peeked = (await tool("pull_feedback", { peek: true }))[0]!;
    expect(peeked).toContain("Read only (peek)");
    expect(peeked).toContain("[n1]");
    expect(calls.some((call) => call.path === "reviews:claim")).toBe(false);
    expect(reviews.read(home).notes.n1!.claimed).toBeUndefined();
    // The pull takes them for the client: no review turn, nothing followed, nothing sent to Edit's agent.
    const pulled = (await tool("pull_feedback", {}))[0]!;
    expect(pulled).toContain("[n1]");
    expect(pulled).toContain("[n2]");
    expect(reviewGuard.inReviewTurn(id)).toBe(false);
    await Bun.sleep(200);
    expect(sent).toEqual([]);
    expect(said).toEqual([]);
    expect(reviews.read(home).notes.n1!.claimed).toBeNumber();
    // The client fixes both notes; Edit's agent changes c2 meanwhile.
    const as = (caller: Caller, work: () => Promise<unknown>) => callers.run(caller, () => agentCalls.run({ active: true, tool: "update_clip" }, work));
    const fade = (clip: string) => (project: { clips: { id: string; fade_in?: number }[] }) => void (project.clips.find((one) => one.id === clip)!.fade_in = 5);
    await as(outside.caller, () => app.store.update(id, "agent", fade("c1") as never));
    await as(IN_APP, () => app.store.update(id, "agent", fade("c2") as never));
    await as(outside.caller, () => app.store.update(id, "agent", fade("c3") as never));
    // Marked after both were fixed: n2 says which was its own, n1 gets what's left of the client's, never Edit's agent's c2.
    const n2 = JSON.parse((await tool("feedback_done", { note: "n2", summary: "music up", clips: ["c3"] }))[0]!) as { changed: string[]; clips: number };
    expect(n2).toMatchObject({ changed: ["20.00–21.00s"], clips: 1 });
    const n1 = JSON.parse((await tool("feedback_done", { note: "n1", summary: "cut later" }))[0]!) as { changed: string[]; clips: number; warning?: string };
    expect(n1).toMatchObject({ changed: ["0.00–1.00s"], clips: 1 });
    expect(n1.warning).toBeUndefined();
    expect(reviews.read(home).notes.n1!.fix!.clips).toEqual(["c1"]);
    // History: the client's own changes are "you", Edit's agent's are named; Edit's agent reads the client by name.
    const theirs = (await tool("edit_history", {}))[0]!;
    expect(theirs).toContain("you (update_clip)");
    expect(theirs).toContain("Edit's agent (update_clip)");
    const ours = (await tool("edit_history", {}, null))[0]!;
    expect(ours).toContain("another agent (codex, over MCP) (update_clip)");
    // Edit's agent at work: the client's answers end with it; Edit's own agent isn't told of itself.
    running = true;
    const busy = await tool("edit_history", {});
    expect(JSON.parse(busy.at(-1)!).agent_running).toMatchObject({ since: "2026-12-01T21:04:02.000Z", why: "Edit started it: (Edit, background) the removal finished" });
    expect((await tool("edit_history", {}, null)).some((one) => one.includes("agent_running"))).toBe(false);
    running = false;
  } finally {
    cleanup();
  }
});
