// trace.ts adopted: an export and an agent turn each read back as a sensible timeline. The export's waits for its
// place, its steps and the engine's chunks under its render; the turn's model calls (tokens), its tool call, its
// compaction and its spend.

import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";

import { Agents } from "../src/agent.ts";
import * as claude from "../src/claude.ts";
import * as diag from "../src/diag.ts";
import { exportCloud, ExportRegistry } from "../src/exports.ts";
import * as mcp from "../src/mcp/index.ts";
import { handlerFor, registerTool, unregisterTool } from "../src/mcp/registry.ts";
import { whileWaiting } from "../src/turn_status.ts";
import type { Project } from "../src/model.ts";
import { join } from "../src/paths.ts";
import * as trace from "../src/trace.ts";
import * as traceRead from "../src/trace_read.ts";
import * as wake from "../src/wake.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";

const was = process.env.EDIT_LOCAL_EXPORTS;
beforeEach(() => {
  // One export at a time here: the second waits its turn.
  process.env.EDIT_LOCAL_EXPORTS = "1";
});
afterEach(() => {
  if (was === undefined) delete process.env.EDIT_LOCAL_EXPORTS;
  else process.env.EDIT_LOCAL_EXPORTS = was;
  wake.stopForTests();
  trace.resetForTests();
});

async function spans(home: string): Promise<trace.SpanRecord[]> {
  await trace.flush();
  return traceRead.read(join(home, "logs"));
}

test("an export reads as a timeline: its wait for a place, its steps, and the engine's chunks under its render", async () => {
  const t = fixtureHome("trace-export");
  const registry = new ExportRegistry(t.home);
  t.app.exports = registry;
  trace.openFile(t.home);
  const plan = spyOn(t.native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 60, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const render = spyOn(t.native.ExportJob, "start").mockImplementation((job, progress) => {
    const id = JSON.parse(job.project.json).id as string;
    return {
      cancel: () => {},
      wait: async () => {
        // The engine's timings of the project's stages, as the native log hands them over (lifecycle.rs `span`).
        for (let n = 0; n < 2; n++) {
          await Bun.sleep(60);
          progress((n + 1) / 2);
          diag.nativeLog({ timing: true, area: "export", name: "export: chunk", ms: 60, subject: id, attrs: JSON.stringify({ frames: 30, decode_wait_ms: 12.5, encode_wait_ms: 3, composite_ms: 40 }) });
        }
        diag.nativeLog({ timing: true, area: "export", name: "export: join", ms: 4, subject: id });
        fs.writeFileSync(job.output, "export");
        return { seconds: 1, bytes: 6 };
      },
    };
  });
  try {
    const project = async (named: string): Promise<Project> => {
      const id = t.store.create(named, { width: 64, height: 36, fps: 30 }).project.id;
      await t.store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 60, type: "solid" })));
      return structuredClone(t.store.get(id)!.project);
    };
    const first = await project("First");
    const second = await project("Second");
    const options = t.native.exportDefaults();
    await registry.start(t.store, t.app.library, first, options, `${t.dir}/first.mp4`, { drive: false, keepLocal: true });
    await registry.start(t.store, t.app.library, second, options, `${t.dir}/second.mp4`, { drive: false, keepLocal: true });
    const until = Date.now() + 10_000;
    while (Date.now() < until && registry.activity().some((one) => one.state !== "done")) await Bun.sleep(20);
    expect(registry.activity().map((one) => one.state)).toEqual(["done", "done"]);

    const all = await spans(t.home);
    const line = traceRead.timeline(all, second.id)!;
    expect(line.job).toMatchObject({ kind: "export", name: "export", outcome: "ok", subject: second.id, title: "Second", key: `export:${second.id}` });
    expect(line.job.attrs).toMatchObject({ frames: 60, format: options.format, bytes: 6 });
    const names = line.spans.map((span) => (span.wait === true ? `waiting for ${span.name}` : span.name));
    expect(names).toEqual(expect.arrayContaining(["footage check", "plan", "room", "prepare footage", "render", "chunk", "join"]));
    // It waited its turn behind the first, said as what it waited on, and that wait is the job's.
    expect(line.job.wait_ms).toBeGreaterThan(50);
    expect(Object.keys(line.job.waits ?? {}).length).toBeGreaterThan(0);
    // The chunks are the render's, with the engine's breakdown.
    const rendering = line.spans.find((span) => span.name === "render")!;
    const chunks = line.spans.filter((span) => span.name === "chunk");
    expect(chunks).toHaveLength(2);
    expect(chunks.every((chunk) => chunk.parent === rendering.id)).toBe(true);
    expect(chunks[0]!.attrs).toEqual({ frames: 30, decode_wait_ms: 12.5, encode_wait_ms: 3, composite_ms: 40 });
    const text = traceRead.timelineText(line, 100);
    expect(text).toContain(`export ${line.job.id} · Second (${second.id})`);
    expect(text).toMatch(/\n\s*\+[\d.]+s\s+\S+\s+(\S+\s+)?\S+\s+render/u);
    expect(text).toMatch(/waiting for (its turn|the encoder|[^\n]+)/u);
    // Its line in the log names it, its wait and where the time went.
    expect(diag.lines(200).some((one) => one.area === "export" && one.message.startsWith(`export ${line.job.id} (Second) done in`) && /most time: .*chunk 120 ms/u.test(one.message))).toBe(true);
  } finally {
    render.mockRestore();
    archive.mockRestore();
    plan.mockRestore();
    t.cleanup();
  }
});

/** A stand-in Claude query the test pushes messages into (claude.test.ts's). */
function fakeQuery() {
  const queue: unknown[] = [];
  let wakeUp: (() => void) | null = null;
  let ended = false;
  const push = (message: unknown) => {
    queue.push(message);
    wakeUp?.();
  };
  const end = () => {
    ended = true;
    wakeUp?.();
  };
  async function* messages() {
    for (;;) {
      while (queue.length > 0) yield queue.shift();
      if (ended) return;
      await new Promise<void>((resolve) => {
        wakeUp = resolve;
      });
      wakeUp = null;
    }
  }
  const query = Object.assign(messages(), { interrupt: async () => end(), close: () => end() });
  return { query: query as unknown as claude.Query, push, end };
}

const stream = (event: Record<string, unknown>) => ({ type: "stream_event", event, parent_tool_use_id: null });
/** get_project's own handler while the turn test stands in for it. */
let standIn: NonNullable<ReturnType<typeof handlerFor>> | null = null;

const settle = async () => {
  for (let i = 0; i < 10; i++) await Bun.sleep(0);
};

test("an agent turn reads as a timeline: its model calls with their tokens, a tool call, a compaction, its spend", async () => {
  const home = fixtureHome("trace-turn");
  trace.openFile(home.home);
  try {
    const project = home.store.create("Turn test", { width: 1920, height: 1080, fps: 30 }).project.id;
    const agents = new Agents(home.store, home.home, 7700);
    const queries: ReturnType<typeof fakeQuery>[] = [];
    agents.findClaude = async () => "/test/claude";
    agents.listClaudeModels = async () => [];
    agents.claudeQuery = async () => {
      const fake = fakeQuery();
      queries.push(fake);
      return fake.query;
    };
    await agents.send(project, "Tighten the intro", null, null);
    const q = queries[0]!;
    q.push({ type: "system", subtype: "init", session_id: "session-1" });
    q.push(stream({ type: "message_start", message: { model: "claude-opus-5-5", usage: { input_tokens: 10, cache_read_input_tokens: 900 } } }));
    await Bun.sleep(20);
    q.push(stream({ type: "message_delta", usage: { output_tokens: 42 } }));
    q.push(stream({ type: "message_stop" }));
    await settle();
    // The tool call the model asked for, as Claude Code makes it through Edit's MCP server: one that waits on renders.
    // Stood in for get_project's own handler while the test runs, put back after: another file in this bun process may
    // have loaded its package (effects tests do), and a tool is registered once.
    const own = handlerFor("get_project");
    standIn = own ?? null;
    if (own !== undefined) unregisterTool("get_project");
    registerTool("get_project", async ({ projectId }) => {
      await whileWaiting(projectId, () => Bun.sleep(25), "the effects' renders");
      return [{ type: "text", text: "drawn" }];
    });
    const answer = (await mcp.dispatch(home.app, { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "get_project", arguments: {} } }, project)) as { result?: { isError?: boolean } };
    expect(answer.result?.isError).toBe(false);
    q.push({ type: "system", subtype: "status", status: "compacting" });
    await Bun.sleep(10);
    q.push({ type: "system", subtype: "compact_boundary", compact_metadata: { pre_tokens: 800_000, post_tokens: 40_000 } });
    q.push(stream({ type: "message_start", message: { model: "claude-opus-5-5", usage: { input_tokens: 40_000 } } }));
    q.push(stream({ type: "message_stop" }));
    q.push({ type: "result", subtype: "success", is_error: false, total_cost_usd: 0.42, usage: { input_tokens: 40_010, cache_read_input_tokens: 900, output_tokens: 42 } });
    q.end();
    await settle();
    expect(agents.withChat(project).running).toBe(false);

    const all = await spans(home.home);
    const line = traceRead.timeline(all, project)!;
    expect(line.job).toMatchObject({ kind: "turn", name: "turn", outcome: "ok", subject: project, title: "Turn test" });
    expect(line.job.attrs).toMatchObject({ calls: 2, tokens_out: 42, usd: 0.42 });
    const calls = line.spans.filter((span) => span.name === "model call");
    expect(calls).toHaveLength(2);
    expect(calls[0]!.attrs).toEqual({ model: "claude-opus-5-5", tokens_in: 910, tokens_cached: 900, tokens_out: 42 });
    expect(calls[0]!.ms).toBeGreaterThanOrEqual(15);
    const tool = line.spans.find((span) => span.name === "tool: get_project")!;
    expect(tool).toMatchObject({ parent: line.job.id, outcome: "ok" });
    // What it waited on is under it, and its waiting counts in the turn's.
    expect(line.spans.find((span) => span.name === "the effects' renders")).toMatchObject({ parent: tool.id, wait: true });
    expect(tool.wait_ms).toBeGreaterThanOrEqual(20);
    expect(line.job.waits?.["the effects' renders"]).toBeGreaterThanOrEqual(20);
    expect(line.spans.find((span) => span.name === "compaction")!.attrs).toEqual({ tokens_before: 800_000, tokens_after: 40_000 });
    const text = traceRead.timelineText(line, 120);
    expect(text).toContain("model call  model claude-opus-5-5, tokens in 910, tokens cached 900, tokens out 42");
    expect(text).toContain("tool: get_project");
    expect(text).toContain("waiting for the effects' renders");
    // Its line in the log: the turn's id and project's name.
    expect(diag.lines(100).some((one) => one.area === "turn" && one.message.startsWith(`turn ${line.job.id} (Turn test) done in`))).toBe(true);
  } finally {
    unregisterTool("get_project");
    if (standIn !== null) registerTool("get_project", standIn.handler, { noProject: standIn.noProject });
    home.cleanup();
  }
});
