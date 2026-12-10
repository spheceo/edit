import { afterAll, beforeAll, expect, test } from "bun:test";

import * as fs from "node:fs";
import * as os from "node:os";
import * as nodePath from "node:path";

import { target } from "../src/cli_client.ts";
import { clock, isOpen, noteLine, saidLine } from "../src/cli_feedback.ts";
import { turnFlags } from "../src/cli_farm.ts";
import { channelNamed, defaultChannel, run as editNew, START, type Channel } from "../src/cli_new.ts";
import { stateLines, type State } from "../src/cli_project.ts";
import { parseTime, run as stills, timeName } from "../src/cli_stills.ts";
import { HELP, startsServer } from "../src/cli.ts";

const CHANNELS: Channel[] = [
  { key: "ch-1", title: "Cuffed & Caught", label: "Channel 1", handle: "@cuffedandcaught" },
  { key: "ch-2", title: "Inspector Ted", label: "Channel 2", handle: "@inspectorted" },
];

test("--channel names a channel by its title, label, handle or key, any case, else a unique part of one", () => {
  expect(channelNamed("cuffed & caught", CHANNELS).key).toBe("ch-1");
  expect(channelNamed("Cuffed and", CHANNELS).key).toBe("ch-1");
  expect(channelNamed("@inspectorted", CHANNELS).key).toBe("ch-2");
  expect(channelNamed("ch-2", CHANNELS).key).toBe("ch-2");
  expect(channelNamed("ted", CHANNELS).key).toBe("ch-2");
  expect(() => channelNamed("channel", CHANNELS)).toThrow("could be Cuffed & Caught or Inspector Ted");
  expect(() => channelNamed("horror", CHANNELS)).toThrow("no channel is called horror: Cuffed & Caught, Inspector Ted");
});

test("with no --channel a new project goes on the channel used last here, else the only one, else it's asked for", () => {
  const projects = [
    { id: "p1764000000000-1", channel: "ch-1" },
    { id: "p1764500000000-2", channel: "ch-2" },
    { id: "p1764900000000-3", channel: null },
    // A channel no longer given: passed over.
    { id: "p1765000000000-4", channel: "ch-gone" },
  ];
  expect(defaultChannel(CHANNELS, projects)).toEqual({ channel: CHANNELS[1]!, why: "the last one used" });
  expect(defaultChannel([CHANNELS[0]!], [])).toEqual({ channel: CHANNELS[0]!, why: "the only one" });
  expect(defaultChannel(CHANNELS, [])).toBeNull();
});

test("stills' times read as seconds, m:ss, h:mm:ss or a frame, and name their files", () => {
  expect(parseTime("14")).toEqual({ time: 14 });
  expect(parseTime("0:14")).toEqual({ time: 14 });
  expect(parseTime("1:02.5")).toEqual({ time: 62.5 });
  expect(parseTime("1:00:03")).toEqual({ time: 3603 });
  expect(parseTime("300f")).toEqual({ frame: 300 });
  expect(() => parseTime("soon")).toThrow("isn't a time");
  expect(timeName({ time: 14 })).toBe("0m14s");
  expect(timeName({ time: 62.5 })).toBe("1m02.5s");
  expect(timeName({ frame: 300 })).toBe("f300");
});

test("a note is one line that fits the terminal: its time, id, the footage there, who said what, how it stands", () => {
  const note = { id: "n7abc123", on: "review" as const, at: 74.2, clip: "Dave's bodycam.mp4", author: "Marc", text: "Cut the pause\nhere, it drags", status: "open", replies: [{ author: "JJ", text: "agreed" }], fix: null };
  expect(clock(74.2)).toBe("1:14");
  expect(clock(3725)).toBe("1:02:05");
  expect(noteLine(note, 200)).toBe(" 1:14  n7abc123  Dave's bodycam.mp4  Marc: Cut the pause here, it drags (+1 reply)  [open]");
  const narrow = noteLine(note, 60);
  expect(narrow.length).toBeLessThanOrEqual(60);
  expect(narrow).toContain("…  [open]");
  // A long status is shortened, never the words (#41: "Jones JJ:…" and the whole reason after it).
  const left = { ...note, status: "left open: Edit's agent didn't get to this note (asked 2 times): it's tried again when the team pulls the feedback in Edit." };
  const line = noteLine(left, 120);
  expect(line.length).toBeLessThanOrEqual(120);
  expect(line).toContain("Marc: Cut the pause here, it drags (+1 reply)  [left open: Edit");
  // A short status shows whole.
  expect(noteLine({ ...note, status: "fixed here, not shared yet" }, 120)).toEndWith("Marc: Cut the pause here, it drags (+1 reply)  [fixed here, not shared yet]");
  expect(line.endsWith("…]")).toBe(true);
  expect(noteLine(left, 70)).toContain("Marc: Cut");
  // A review note's long id is shown by its start, which edit feedback done takes.
  expect(noteLine({ ...note, id: "s575ybdtq0r1m2n3b4v5c6x7z8a9s0d1" }, 120)).toStartWith(" 1:14  s575ybdtq0  Dave's");
  expect([note, left, { ...note, status: "done" }, { ...note, status: "fixed here, not shared yet" }].map(isOpen)).toEqual([true, true, false, false]);
});

test("edit feedback done says how the note stands in words, not the tool's JSON", () => {
  const said = JSON.stringify({ changed: ["0.00–3.00s"], clips: 1, note: "s57abc", status: "fixed in the edit; not on the review yet" });
  expect(saidLine(said)).toBe("s57abc: fixed in the edit; not on the review yet (changed: 0.00–3.00s)");
  expect(saidLine(JSON.stringify({ changed: [], note: "s57abc", status: "fixed", warning: "nothing you changed" }))).toBe("s57abc: fixed\nnothing you changed");
  expect(saidLine("left s57abc open, saying why on the review")).toBe("left s57abc open, saying why on the review");
});

test("edit do's --budget is US dollars and --model is passed on as given", () => {
  const given = (values: Record<string, string>) => ({ get: (name: string) => values[name] });
  expect(turnFlags(given({ budget: "$12.50", model: "opus" }))).toEqual({ budget: 12.5, model: "opus" });
  expect(turnFlags(given({}))).toEqual({});
  expect(() => turnFlags(given({ budget: "lots" }))).toThrow("--budget is US dollars");
  expect(() => turnFlags(given({ budget: "3" }))).toThrow("at least $5");
  expect(turnFlags(given({ budget: "5" }))).toEqual({ budget: 5 });
});

test("a project's state reads as lines: its import, agent, lock, renders, export, farm tasks, waits and questions", () => {
  const state: State = {
    id: "p1-1",
    short: "k3x9a",
    name: "Airport",
    import: { state: "waiting", done: 2, total: 3, line: "waiting for an answer (edit answer)" },
    questions: [{ id: "abcde", kind: "footage", asks: "“cam 2” couldn't be fetched: is there another link for it?", answers: "another link, or skip" }],
    agent: { running: true, since: Date.now() - 125_000, queued: 1, budget: 20, first: null },
    lock: { cloud: true, holder: "kenobi", here: false },
    renders: "rendering the intro effect · 10 of 90 frames",
    library: ["board's library copy failed try 1 of 4; trying again"],
    export: null,
    share: null,
    waiting: ["its first message waits for its channel to be taught"],
  };
  const tasks = [{ shortId: "l6ihm", kind: "export", state: "placed", projectId: "p1-1", progress: 0, step: null, why: null, machine: "kenobi", place: "2nd on kenobi, after x1y2z · starts ~12 min" }];
  expect(stateLines(state, tasks, "  ")).toEqual([
    "  Import: waiting for an answer (edit answer)",
    "  Agent: working for 2m (budget $20) · 1 message queued",
    "  Lock: held by kenobi",
    "  Renders: rendering the intro effect · 10 of 90 frames",
    "  Library: board's library copy failed try 1 of 4; trying again",
    "  Farm: export l6ihm placed · 2nd on kenobi, after x1y2z · starts ~12 min",
    "  Waiting: its first message waits for its channel to be taught",
    "  Question abcde: “cam 2” couldn't be fetched: is there another link for it?\n    edit answer k3x9a abcde <another link, or skip>",
  ]);
});

test("the new commands are in the help, and only the ones that ask Edit to do something start it", () => {
  for (const words of ["edit new <script-url>", "edit answer <id> <question> <value>", "edit feedback <id|review link>", "edit feedback done|unfixed|answer", "edit stills <id> <time>", "edit agents", "--budget <usd>"]) expect(HELP).toContain(words);
  expect(startsServer("new", ["https://docs.google.com/document/d/x"])).toBe(true);
  expect(startsServer("stills", ["k3x", "0:14"])).toBe(true);
  expect(startsServer("agents", [])).toBe(false);
  expect(startsServer("feedback", ["k3x"])).toBe(false);
  expect(startsServer("feedback", ["done", "n1", "trimmed"])).toBe(true);
});

// ── edit new and edit stills against a stand-in Edit ──

type Call = { method: string; path: string; body: unknown };
const calls: Call[] = [];
let fake: ReturnType<typeof Bun.serve> | null = null;
let home = "";
const PNG = Buffer.from("89504e470d0a1a0a", "hex");

beforeAll(() => {
  home = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-cli-new-"));
  let made = 0;
  fake = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const url = new URL(request.url);
      const body = request.method === "GET" || request.method === "DELETE" ? null : await request.json();
      calls.push({ method: request.method, path: url.pathname + url.search, body });
      const path = url.pathname;
      if (path === "/api/health") return Response.json({ name: "edit", machine: "test", version: "0", busy: [] });
      if (path === "/api/channels") return Response.json({ channels: CHANNELS });
      if (path === "/api/host/projects") return Response.json({ projects: [{ id: "p1764000000000-1", name: "Old", channel: "ch-2" }, { id: "p1764000000000-9", name: "Stills", channel: null }] });
      if (path === "/api/scripts/preview") {
        const given = (body as { url: string }).url;
        if (given.includes("broken")) return Response.json({ error: "That Doc has no linked footage ranges." }, { status: 400 });
        return Response.json({ title: given.includes("two") ? "Second case" : "First case", files: 2 });
      }
      if (path === "/api/projects" && request.method === "POST") return Response.json({ project: { id: `p176500000000${++made}-1`, name: (body as { name: string }).name } });
      if (/^\/api\/projects\/[^/]+\/script$/u.test(path)) {
        if (path.includes("p1765000000002")) return Response.json({ error: "a script is importing into this project" }, { status: 409 });
        return Response.json({ job: { state: "downloading", files: [] } });
      }
      if (path.endsWith("/first-prompt")) return Response.json({ ok: true });
      if (request.method === "DELETE") return Response.json({ ok: true });
      if (path === "/api/projects/p1764000000000-9") return Response.json({ project: { settings: { width: 1920, height: 1080 } } });
      if (path === "/mcp") return Response.json({ jsonrpc: "2.0", id: 1, result: { content: [{ type: "image", mimeType: "image/png", data: PNG.toString("base64") }] } });
      return Response.json({ error: `no route ${path}` }, { status: 404 });
    },
  });
  target.port = fake.port ?? 0;
  target.home = home;
  target.start = false;
});

afterAll(() => {
  void fake?.stop(true);
  fs.rmSync(home, { recursive: true, force: true });
});

/** What `fn` printed to stdout and stderr, and whether it exited. */
async function printed(fn: () => Promise<void>): Promise<{ out: string[]; err: string[]; exit: number | null }> {
  const out: string[] = [];
  const err: string[] = [];
  const log = console.log;
  const error = console.error;
  const exit = process.exit;
  let code: number | null = null;
  console.log = (...words: unknown[]) => void out.push(words.join(" "));
  console.error = (...words: unknown[]) => void err.push(words.join(" "));
  process.exit = ((given?: number) => {
    code = given ?? 0;
  }) as typeof process.exit;
  try {
    await fn();
  } finally {
    console.log = log;
    console.error = error;
    process.exit = exit;
  }
  return { out, err, exit: code };
}

test("edit new makes a project of each link at once, on the channel used last, starts each first edit, and leaves nothing of a refused one", async () => {
  calls.length = 0;
  const said = await printed(() => editNew(["https://docs.google.com/document/d/one", "https://docs.google.com/document/d/two", "--start"]));
  // Its channel said once: the one used last here.
  expect(said.err[0]).toBe("edit: on Inspector Ted (the last one used; a Trello card's own channel wins, and --channel picks another)");
  // The first made is printed (id · short id · name); the second's script was refused: said, its project deleted, exit 1.
  expect(said.out).toHaveLength(1);
  expect(said.out[0]).toMatch(/^p1765000000001-1 {2}[a-z2-7]{5} {2}(First case|Second case)$/u);
  expect(said.err.some((line) => line.includes("a script is importing into this project"))).toBe(true);
  expect(said.exit).toBe(1);
  const made = calls.filter((call) => call.path === "/api/projects" && call.method === "POST");
  expect(made.map((call) => call.body)).toEqual([
    { name: expect.any(String), channel: "ch-2", person: true },
    { name: expect.any(String), channel: "ch-2", person: true },
  ]);
  expect(calls.some((call) => call.method === "DELETE" && call.path === "/api/projects/p1765000000002-1")).toBe(true);
  expect(calls.filter((call) => call.path.endsWith("/first-prompt")).map((call) => [call.path, call.body])).toEqual([["/api/projects/p1765000000001-1/first-prompt", { text: START }]]);
});

test("edit new takes --channel and --name, and refuses a script it can't read without making anything", async () => {
  calls.length = 0;
  const one = await printed(() => editNew(["https://docs.google.com/document/d/one", "--channel", "cuffed", "--name", "Airport case"]));
  expect(one.exit).toBeNull();
  expect(calls.find((call) => call.path === "/api/projects")?.body).toEqual({ name: "Airport case", channel: "ch-1", person: true });
  expect(calls.some((call) => call.path.endsWith("/first-prompt"))).toBe(false);
  calls.length = 0;
  const broken = await printed(() => editNew(["https://docs.google.com/document/d/broken"]));
  expect(broken.exit).toBe(1);
  expect(broken.err.at(-1)).toContain("That Doc has no linked footage ranges.");
  expect(calls.some((call) => call.path === "/api/projects")).toBe(false);
  await expect(editNew(["https://a", "https://b", "--name", "x"])).rejects.toThrow("--name names one project");
});

test("edit stills draws each time at the edit's own size and writes it as a file, printing its path", async () => {
  calls.length = 0;
  const out = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-stills-"));
  try {
    const said = await printed(() => stills(["p1764000000000-9", "0:03", "300f", "--out", out]));
    expect(said.out).toHaveLength(2);
    expect(said.out[0]).toMatch(/-0m03s\.png$/u);
    expect(said.out[1]).toMatch(/-f300\.png$/u);
    for (const file of said.out) expect(fs.readFileSync(file)).toEqual(PNG);
    const asked = calls.filter((call) => call.path.startsWith("/mcp")).map((call) => (call.body as { params: { arguments: unknown } }).params.arguments);
    expect(asked).toEqual([
      { project_id: "p1764000000000-9", time: 3, max_size: 1920 },
      { project_id: "p1764000000000-9", frame: 300, max_size: 1920 },
    ]);
  } finally {
    fs.rmSync(out, { recursive: true, force: true });
  }
});
