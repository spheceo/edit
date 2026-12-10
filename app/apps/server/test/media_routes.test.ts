// The media package's routes: the library, the Drive link and
// the agent panel.

import { afterAll, beforeAll, expect, test } from "bun:test";

import { Agents } from "../src/agent.ts";
import type { App } from "../src/app.ts";
import type * as claude from "../src/claude.ts";
import { baseRouter, respond } from "../src/http/server.ts";
import * as fs from "node:fs";

import { routes } from "../src/media_tools.ts";
import * as modelChoice from "../src/model_choice.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({
    GOOGLE_DRIVE_CLIENT_ID: "id",
    GOOGLE_DRIVE_CLIENT_SECRET: "secret",
    GOOGLE_DOCS_REFRESH_TOKEN: "refresh",
    EDIT_LIBRARY_FOLDER: "root",
  });
});

afterAll(() => {
  restore();
  mock.stop();
});

function asker(app: App) {
  const router = baseRouter();
  routes(router);
  return async (method: string, path: string, body?: unknown) => {
    const headers = new Headers({ host: "localhost:7700" });
    if (body !== undefined) headers.set("content-type", "application/json");
    const response = (await respond(
      app,
      router,
      new Request(`http://localhost:7700${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) }),
      null,
    ))!;
    const text = await response.text();
    return { status: response.status, text, json: () => JSON.parse(text) as Record<string, unknown> };
  };
}

test("the library route lists Drive, and says when it can't (503)", async () => {
  const { app, cleanup } = fixtureHome("routes-library");
  try {
    const ask = asker(app);
    const listed = await ask("GET", "/api/library");
    expect(listed.status).toBe(200);
    expect(listed.text).toBe('{"sounds":[],"guide":""}');
    expect((await ask("GET", "/api/library?refresh=maybe")).status).toBe(400);
    mock.on("GET", "/www.googleapis.com/drive/v3/files", () => Response.json({ error: { message: "nope" } }, { status: 403 }), 1);
    const refused = await ask("GET", "/api/library?refresh=true");
    expect(refused.status).toBe(503);
    expect(refused.json()).toEqual({ error: "Google Drive refused the sound library (403): nope" });
    const missing = await ask("POST", "/api/projects/p1/library", { sound: "x" });
    expect(missing.status).toBe(422);
    expect(missing.text).toContain("missing field `origin`");
  } finally {
    cleanup();
  }
});

test("the agent panel's routes", async () => {
  const { app, cleanup } = fixtureHome("routes-agent");
  try {
    const ask = asker(app);
    const project = app.store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    expect((await ask("GET", "/api/projects/nope/agent")).json()).toEqual({ error: "no such project" });
    expect((await ask("GET", `/api/projects/${project}/agent`)).text).toBe('{"effort":null,"entries":[],"model":null,"model_name":"Opus 5.5","queue":[],"running":false}');
    const empty = await ask("POST", `/api/projects/${project}/agent`, { text: "  " });
    expect(empty.status).toBe(400);
    expect(empty.json()).toEqual({ error: "say something" });
    expect((await ask("POST", `/api/projects/${project}/agent/stop`)).text).toBe('{"dropped":0,"ok":true}');
  } finally {
    cleanup();
  }
});

test("a message sent again with its send_id (its answer lost) is the same message: answered as taken, never sent twice", async () => {
  const { app, cleanup } = fixtureHome("routes-agent-once");
  // A turn that takes a moment to start, and a queued message: what the panel keeps, as agent.ts keeps it.
  const entries: { kind: string; text: string; send_id?: string }[] = [];
  const queue: { id: string; text: string; send_id?: string }[] = [];
  const sent: string[] = [];
  let starting: () => void = () => {};
  let running = false;
  (app as unknown as { agents: unknown }).agents = {
    chat: () => ({ running, entries, queue }),
    message: async (_id: string, text: string, _model: null, _effort: null, _context: string, _attached: unknown[], _playhead: null, sendId: string | null) => {
      sent.push(text);
      if (running) {
        const item = { id: `queued-${sent.length}`, text, ...(sendId === null ? {} : { send_id: sendId }) };
        queue.push(item);
        return item;
      }
      await new Promise<void>((resolve) => (starting = resolve));
      entries.push({ kind: "user", text, ...(sendId === null ? {} : { send_id: sendId }) });
      running = true;
      return null;
    },
  };
  try {
    const ask = asker(app);
    const project = app.store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    // Sent again while the first is still being taken: the first's answer.
    const first = ask("POST", `/api/projects/${project}/agent`, { text: "make it red", send_id: "a1" });
    await Bun.sleep(20);
    const again = ask("POST", `/api/projects/${project}/agent`, { text: "make it red", send_id: "a1" });
    await Bun.sleep(20);
    starting();
    expect([(await first).json(), (await again).json()]).toEqual([{ ok: true }, { ok: true }]);
    // Sent again once it's in the chat (the connection dropped, or Edit restarted since).
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "make it red", send_id: "a1" })).json()).toEqual({ ok: true });
    expect(sent).toEqual(["make it red"]);
    // Queued while the turn runs: sent again, its place in the queue.
    const queued = (await ask("POST", `/api/projects/${project}/agent`, { text: "and a stamp", send_id: "b2" })).json();
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "and a stamp", send_id: "b2" })).json()).toEqual(queued);
    expect(queue.length).toBe(1);
    // Another id is another message; one with no id is as ever.
    await ask("POST", `/api/projects/${project}/agent`, { text: "and a stamp", send_id: "c3" });
    await ask("POST", `/api/projects/${project}/agent`, { text: "and a stamp" });
    expect(sent).toEqual(["make it red", "and a stamp", "and a stamp", "and a stamp"]);
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "hi", send_id: "no spaces" })).status).toBe(400);
  } finally {
    cleanup();
  }
});

test("a message's budget rides that message: one refused, or sent again, leaves the next turn at the usual limits", async () => {
  const { app, cleanup } = fixtureHome("routes-agent-budget");
  const agents = new Agents(app.store, app.store.home, 7700);
  const asked: claude.Options[] = [];
  agents.findClaude = async () => "/test/claude";
  agents.listClaudeModels = async () => [];
  // A turn that ends as soon as it starts.
  agents.claudeQuery = async (params) => {
    asked.push(params.options);
    async function* messages() {
      yield { type: "system", subtype: "init", session_id: "s1" };
      yield { type: "result", subtype: "success", is_error: false, usage: {} };
    }
    return Object.assign(messages(), { interrupt: async () => undefined, close: () => {} }) as unknown as claude.Query;
  };
  (app as unknown as { agents: unknown }).agents = agents;
  const ended = async (project: string) => {
    for (let i = 0; i < 100 && agents.turn(project).running; i++) await Bun.sleep(10);
  };
  try {
    const ask = asker(app);
    const project = app.store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    // Refused: another computer holds the edit.
    const mayWrite = app.store.mayWrite.bind(app.store);
    app.store.mayWrite = async () => {
      throw new Error("kenobi is editing it");
    };
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "Tighten the intro", budget_usd: "7.5", send_id: "f1-0" })).status).toBe(423);
    app.store.mayWrite = mayWrite;
    // The person types in the editor: the usual limits.
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "Make it red" })).status).toBe(200);
    await ended(project);
    expect(asked[0]!.maxBudgetUsd).toBeUndefined();
    // Taken with its budget; sent again (its answer lost) with another, the first's answer and nothing kept.
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "Now the outro", budget_usd: "5", send_id: "f2-0" })).status).toBe(200);
    await ended(project);
    expect(asked[1]!.maxBudgetUsd).toBe(5);
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "Now the outro", budget_usd: "9", send_id: "f2-0" })).json()).toEqual({ ok: true });
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "And the music" })).status).toBe(200);
    await ended(project);
    expect(asked).toHaveLength(3);
    expect(asked[2]!.maxBudgetUsd).toBeUndefined();
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "x", budget_usd: "-1" })).status).toBe(400);
    expect((await ask("POST", `/api/projects/${project}/agent`, { text: "x", budget_usd: "3" })).status).toBe(400);
  } finally {
    cleanup();
  }
});

test("the model menu's pick: Opus at medium until picked, kept in the home, anything unknown taken as the default", async () => {
  const { app, home, cleanup } = fixtureHome("routes-models");
  try {
    const ask = asker(app);
    const edit = { edit_effort: "high", projects: {} } as const;
    expect((await ask("GET", "/api/models")).text).toBe('{"edit_effort":"high","effort":"medium","projects":{},"revision":"claude-opus-5-5"}');
    expect((await ask("PUT", "/api/models", { revision: "claude-sonnet-5-5" })).json()).toEqual({ effort: "medium", revision: "claude-sonnet-5-5", ...edit });
    expect((await ask("PUT", "/api/models", { effort: "max" })).json()).toEqual({ effort: "max", revision: "claude-sonnet-5-5", ...edit });
    expect((await ask("PUT", "/api/models", { effort: "xhigh" })).json()).toEqual({ effort: "xhigh", revision: "claude-sonnet-5-5", ...edit });
    expect(JSON.parse(fs.readFileSync(`${home}/models.json`, "utf8"))).toEqual({ revision: "claude-sonnet-5-5", effort: "xhigh", ...edit });
    // Edit's level, kept apart from the other chats' (neither changes the other).
    expect((await ask("PUT", "/api/models", { edit_effort: "low" })).json()).toEqual({ effort: "xhigh", revision: "claude-sonnet-5-5", edit_effort: "low", projects: {} });
    expect((await ask("PUT", "/api/models", { effort: "medium" })).json()).toEqual({ effort: "medium", revision: "claude-sonnet-5-5", edit_effort: "low", projects: {} });
    // A project's own model (Sphe, Nov 16): kept for it alone, the others' picks untouched; one not a model takes it back to Opus.
    expect((await ask("PUT", "/api/models", { project: "p1", model: "claude-fable-5-2" })).json()).toMatchObject({ revision: "claude-sonnet-5-5", projects: { p1: "claude-fable-5-2" } });
    expect((await ask("PUT", "/api/models", { project: "p2", model: "claude-sonnet-5-5" })).json()).toMatchObject({ projects: { p1: "claude-fable-5-2", p2: "claude-sonnet-5-5" } });
    expect((await ask("PUT", "/api/models", { project: "p2", model: "gpt-6" })).json()).toMatchObject({ projects: { p1: "claude-fable-5-2" } });
    expect((await ask("PUT", "/api/models", { project: 3, model: "claude-opus-5-5" })).status).toBe(400);
    expect(JSON.parse(fs.readFileSync(`${home}/models.json`, "utf8"))).toEqual({ revision: "claude-sonnet-5-5", effort: "medium", edit_effort: "low", projects: { p1: "claude-fable-5-2" } });
    // A saved file from before: its Mac-wide model is gone (a new project opens on Opus), its legacy hq_effort kept as edit_effort.
    fs.writeFileSync(`${home}/models.json`, JSON.stringify({ revision: "claude-sonnet-5-5", effort: "low", hq_model: "claude-fable-5-2", hq_effort: "max" }));
    modelChoice.use(`${home}/elsewhere`);
    modelChoice.use(home);
    expect(modelChoice.current()).toEqual({ revision: "claude-sonnet-5-5", effort: "low", edit_effort: "max", projects: {} });
    expect((await ask("PUT", "/api/models", { revision: "gpt-6", effort: "ultra", edit_effort: "ultra" })).json()).toEqual({ effort: "medium", revision: "claude-opus-5-5", ...edit });
    expect((await ask("PUT", "/api/models", ["x"])).status).toBe(400);
  } finally {
    modelChoice.save({});
    cleanup();
  }
});

test("the Drive link route checks the project's link (none here)", async () => {
  const { app, cleanup } = fixtureHome("routes-drive");
  try {
    const ask = asker(app);
    const project = app.store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    expect((await ask("GET", `/api/projects/${project}/drive`)).text).toBe('{"drive":null}');
    const gone = await ask("GET", "/api/projects/nope/drive");
    expect(gone.status).toBe(404);
    expect(gone.json()).toEqual({ error: "no such project" });
  } finally {
    cleanup();
  }
});
