// Edit's MCP server (apps/relay/src/bots/): who may call it, what its tools ask of the person's computers, and what it
// tells the bots that asked to be told.

import { createHmac } from "node:crypto";
import { exportJWK, generateKeyPair, SignJWT, createLocalJWKSet, type JWK } from "jose";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { bots, BotEvents, type BotsEnv } from "../../../relay/src/bots";
import { goodAddress, tellBots } from "../../../relay/src/bots/events";
import { alike, publicly } from "../../../relay/src/bots/reports";
import { livePortCtx } from "../../../relay/src/db/port-kit";
import { local } from "../../../relay/src/db/local";
import { answerOf } from "../../../relay/src/db/ports";
import { SCHEMA } from "../../../relay/src/db/rows";
import relay, { type Env } from "../../../relay/src/index";

const ISSUER = "https://accounts.example.test";
const HERE = "https://edit.spheceo.com/mcp";
const MODERN = "2026-07-28";
const PROJECT = "p1797921731351-7";
let key: CryptoKey;
let jwk: JWK;

beforeAll(async () => {
  const pair = await generateKeyPair("RS256", { extractable: true });
  key = pair.privateKey;
  jwk = { ...(await exportJWK(pair.publicKey)), kid: "k1", alg: "RS256", use: "sig" };
});

type Json = any; // Answers off the wire, asserted on.

const token = (claims: Record<string, unknown> = {}, aud = HERE) =>
  new SignJWT({ perms: ["use"], admin: false, bot: { name: "Grok Bot", site: "grok.com", connection: "bot-1" }, ...claims })
    .setProtectedHeader({ alg: "RS256", kid: "k1" })
    .setIssuer(ISSUER)
    .setAudience(aud)
    .setSubject("person-1")
    .setIssuedAt()
    .setExpirationTime("1h")
    .sign(key);

/** A Durable Object's storage, in memory. */
function memory() {
  const kept = new Map<string, unknown>();
  let alarm: number | null = null;
  return {
    get: async <T,>(name: string) => structuredClone(kept.get(name)) as T | undefined,
    put: async (name: string, value: unknown) => void kept.set(name, structuredClone(value)),
    delete: async (name: string) => kept.delete(name),
    list: async <T,>({ prefix }: { prefix: string }) => new Map([...kept].filter(([name]) => name.startsWith(prefix)).sort(([a], [b]) => (a < b ? -1 : 1))) as Map<string, T>,
    getAlarm: async () => alarm,
    setAlarm: async (at: number) => void (alarm = at),
    ring: () => (alarm = null),
    due: () => alarm,
  };
}

interface Asked {
  host: string;
  method: string;
  path: string;
  body: Json;
  headers: Headers;
}

let clock = 0;
let asked: Asked[];
/** What the internet answers: a computer's routes by "METHOD path", or whole hosts. */
let answers: Record<string, (one: Asked) => Response | unknown>;
let devices: Json[];
let store: ReturnType<typeof memory>;
let object: BotEvents;
let env: BotsEnv;

const send = async (input: string | URL | Request, init: RequestInit = {}) => {
  const url = new URL(String(input));
  const one: Asked = { host: url.host, method: init.method ?? "GET", path: url.pathname + url.search, body: typeof init.body === "string" ? JSON.parse(init.body) : undefined, headers: new Headers(init.headers) };
  asked.push(one);
  const answer = answers[`${one.host} ${one.method} ${url.pathname}`] ?? answers[`${one.method} ${url.pathname}`] ?? answers[one.host];
  if (answer === undefined) return Response.json({ error: "not found" }, { status: 404 });
  const said = await answer(one);
  return said instanceof Response ? said : Response.json(said);
};

const live = (score: number, total = 16) => ({ score, memory: { used: 4 * 1024 ** 3, total: total * 1024 ** 3 }, build: "nightly-1", agents: 0, exports: 0, working: [] });
const state = (more: Json = {}) => ({ id: PROJECT, name: "Secret Case", agent: { running: false, queued: 0 }, lock: { cloud: true, here: true, holder: null }, questions: [], waiting: [], import: null, export: null, share: null, renders: null, ...more });
const MINI = "edit-00000000000000aa.spheceo.com";
const BOOK = "edit-00000000000000bb.spheceo.com";

beforeEach(() => {
  useKeys(createLocalJWKSet({ keys: [jwk] }));
  readCutOffsWith(async () => Response.json({ revoked: [] }));
  vi.spyOn(console, "log").mockImplementation(() => {});
  clock = Date.parse("2026-12-22T12:00:00Z");
  asked = [];
  devices = [
    { machine: "machine-mini", name: "Mac mini", hostname: MINI, online: true },
    { machine: "machine-book", name: "MacBook Pro", hostname: BOOK, online: true },
  ];
  answers = {
    [`${MINI} GET /api/bots/computer`]: () => live(20),
    [`${BOOK} GET /api/bots/computer`]: () => live(90),
    "GET /api/channels": () => ({ channels: [{ key: "ch-1", title: "The Fear Factory" }, { key: "ch-2", title: "Bodycam Files" }] }),
    "GET /api/host/projects": () => ({ projects: [{ id: PROJECT, name: "Secret Case", channel: "ch-2", here: true, modified_ms: 5 }] }),
    "GET /api/host/jobs": () => ({ jobs: [] }),
    "accounts.example.test": () => ({ connected: true }),
  };
  store = memory();
  env = {
    ACCOUNTS_ISSUER: ISSUER,
    GITHUB_ISSUES_TOKEN: "key",
    DEVICES: { idFromName: (name) => name, get: () => ({ fetch: async () => Response.json({ devices }) }) },
    BOTS: { idFromName: (name) => name, get: () => object },
  };
  object = new BotEvents({ storage: store }, env, send as typeof fetch, () => clock);
});

afterEach(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});

const post = async (message: Json, headers: Record<string, string> = {}, bearer?: string) =>
  bots(new Request(HERE, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${bearer ?? (await token())}`, ...headers }, body: JSON.stringify(message) }), new URL(HERE), env, send);
const rpc = async (method: string, params: Json = {}, bearer?: string): Promise<Json> => (await post({ jsonrpc: "2.0", id: 1, method, params }, {}, bearer)).json();
/** A tool's answer: its JSON, or `{refused}`. */
const use = async (name: string, args: Json = {}, bearer?: string): Promise<Json> => {
  const { result } = await rpc("tools/call", { name, arguments: args }, bearer);
  if (result.isError) return { refused: result.content[0].text };
  return result.content.length > 1 ? result.content : JSON.parse(result.content[0].text);
};
const tell = (event: Json) => object.fetch(new Request("https://bots/tell", { method: "POST", body: JSON.stringify({ sub: "person-1", at: clock, machine: "machine-mini", computer: "Mac mini", ...event }) }));
/** Rings the alarm until nothing is due by `until`. */
const ring = async (until = clock) => {
  for (let times = 0; times < 20 && store.due() !== null && store.due()! <= until; times++) {
    clock = Math.max(clock, store.due()!);
    store.ring();
    await object.alarm();
  }
  clock = Math.max(clock, until);
};

describe("who may call it", () => {
  it("says where to sign in, to a bot that hasn't", async () => {
    const answer = await bots(new Request(HERE, { method: "POST", body: "{}" }), new URL(HERE), env, send);
    expect(answer.status).toBe(401);
    expect(answer.headers.get("www-authenticate")).toContain('resource_metadata="https://edit.spheceo.com/.well-known/oauth-protected-resource/mcp"');
    const where = new URL("/.well-known/oauth-protected-resource/mcp", HERE);
    expect(await (await bots(new Request(where), where, env, send)).json()).toMatchObject({ resource: HERE, authorization_servers: [ISSUER] });
  });

  it("takes only a bot's token made for it: never a person's, another server's, or one from before a sign-out", async () => {
    expect((await post({}, {}, await token({ bot: undefined }))).status).toBe(401);
    expect((await post({}, {}, await token({}, "edit"))).status).toBe(401);
    expect((await post({}, {}, await token({}, "https://elsewhere.example/mcp"))).status).toBe(401);
    expect((await post({ jsonrpc: "2.0", id: 1, method: "ping" })).status).toBe(200);
    readCutOffsWith(async () => Response.json({ revoked: [{ sub: "person-1", at: Date.now() + 1000, aud: "edit" }] }));
    expect((await post({ jsonrpc: "2.0", id: 1, method: "ping" })).status).toBe(401);
  });

  it("gives a bot's token nothing of the relay's own, whatever audience it claims", async () => {
    for (const bearer of [await token(), await token({}, "edit")]) {
      for (const path of ["/v1/devices", "/v1/devices/machine-mini", "/v1/cloud/convex", "/v1/bots/events", "/v1/bots/report", "/v1/transcribe"]) {
        const answer = await relay.fetch(new Request(`https://relay${path}`, { method: path.endsWith("mini") ? "DELETE" : "POST", body: path.endsWith("mini") ? undefined : "{}", headers: { authorization: `Bearer ${bearer}` } }), env as Env);
        expect(answer.status, path).toBe(401);
      }
    }
  });

  it("refuses a person who may not use Edit, and a page that isn't https", async () => {
    const answer = await post({ jsonrpc: "2.0", id: 1, method: "ping" }, {}, await token({ perms: [] }));
    expect(answer.status).toBe(403);
    expect((await answer.json()).error).toContain("You do not have permission");
    expect((await post({ jsonrpc: "2.0", id: 1, method: "ping" }, { origin: "http://evil.example" })).status).toBe(403);
  });
});

describe("the protocol", () => {
  it("answers a client that shakes hands first", async () => {
    expect((await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {} })).result).toMatchObject({ protocolVersion: "2025-06-18", serverInfo: { name: "edit" } });
    expect((await rpc("initialize", { protocolVersion: "1999-01-01" })).result.protocolVersion).toBe("2025-11-25");
    expect((await post({ jsonrpc: "2.0", method: "notifications/initialized" })).status).toBe(202);
    const { tools } = (await rpc("tools/list")).result;
    expect(tools.length).toBeGreaterThan(12);
    for (const tool of tools) expect(tool.inputSchema.type).toBe("object");
  });

  it("answers one that doesn't, whose headers must agree with what it sends", async () => {
    const _meta = { "io.modelcontextprotocol/protocolVersion": MODERN, "io.modelcontextprotocol/clientCapabilities": {} };
    const ask = (method: string, params: Json, headers: Record<string, string>) => post({ jsonrpc: "2.0", id: 1, method, params: { _meta, ...params } }, { "mcp-protocol-version": MODERN, "mcp-method": method, ...headers });
    expect((await (await ask("server/discover", {}, {})).json()).result).toMatchObject({ resultType: "complete", supportedVersions: [MODERN] });
    expect((await (await ask("tools/list", {}, { "mcp-method": "ping" })).json()).error.code).toBe(-32020);
    expect((await (await ask("tools/call", { name: "list_channels" }, { "mcp-name": "list_work" })).json()).error.code).toBe(-32020);
    expect((await ask("tools/call", { name: "list_channels" }, { "mcp-name": "=?base64?bGlzdF9jaGFubmVscw==?=" })).status).toBe(200);
    expect((await ask("nothing/here", {}, {})).status).toBe(404);
    expect((await (await ask("ping", { _meta: { ..._meta, "io.modelcontextprotocol/protocolVersion": "2099-01-01" } }, { "mcp-protocol-version": "2099-01-01" })).json()).error).toMatchObject({ code: -32022, data: { supported: [MODERN] } });
  });
});

describe("its tools", () => {
  it("send each call to the person's own computers with the bot's own token, and never say where they are", async () => {
    const answer = await use("list_computers");
    expect(answer.computers.map((one: Json) => [one.name, one.suggested])).toEqual([["Mac mini", false], ["MacBook Pro", true]]);
    expect(JSON.stringify(answer)).not.toContain("spheceo.com");
    expect(asked.map((one) => one.headers.get("x-edit-device"))).toEqual(["machine-mini", "machine-book"]);
    expect(asked[0].headers.get("authorization")).toMatch(/^Bearer eyJ/u);
  });

  it("change how Edit runs on the computer they name, and only once its Edit can", async () => {
    answers[`${MINI} PUT /api/bots/computer`] = () => ({ start_at_login: true, show_in: "menu-bar" });
    expect((await use("change_computer", { computer: "Mac mini", start_at_login: true })).refused).toContain("needs updating");
    const before = answers[`${MINI} GET /api/bots/computer`];
    answers[`${MINI} GET /api/bots/computer`] = (one: Asked) => ({ ...(before(one) as Json), start_at_login: false, show_in: "dock" });
    expect(await use("change_computer", { computer: "Mac mini", start_at_login: true, show_in: "menu-bar" })).toEqual({ computer: "Mac mini", start_at_login: true, show_in: "menu-bar" });
    expect(asked.filter((one) => one.method === "PUT").map((one) => [one.host, one.body])).toEqual([[MINI, { start_at_login: true, show_in: "menu-bar" }]]);
    expect((await use("change_computer", { computer: "Mac mini" })).refused).toContain("Say what to change");
    expect((await use("change_computer", { start_at_login: true })).refused).toContain("computer is needed");
  });

  it("update a computer's Edit when it's idle, or now with its agents paused, and only one that can be", async () => {
    answers["POST /api/bots/update"] = (one) => ({ updating: true, to: "nightly-2", now: one.body.pause ? "Updating" : "Once idle" });
    expect((await use("update_computer", { computer: "Mac mini" })).refused).toContain("too old");
    expect(asked.some((one) => one.method === "POST")).toBe(false);
    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), update: { enabled: true, available: "nightly-2", phase: "idle", waits_for_idle: false }, needs_you: [{ work: `edit:${PROJECT}`, name: "Secret Case", asks: "Which county?" }] });
    expect((await use("list_computers")).computers[0]).toMatchObject({ edit_build: "nightly-1", update: { available: "nightly-2" }, needs_you: [{ asks: "Which county?" }] });
    expect(await use("update_computer", { computer: "Mac mini" })).toMatchObject({ computer: "Mac mini", now: "Once idle" });
    expect(await use("update_computer", { computer: "Mac mini", pause_first: true })).toMatchObject({ now: "Updating" });
    expect(asked.filter((one) => one.method === "POST").map((one) => [one.host, one.body])).toEqual([[MINI, { pause: false }], [MINI, { pause: true }]]);
  });

  it("say what's new: in the latest build, in one, between two, and in what a computer updates to", async () => {
    const release = (build: string, day: string, body: string, more: Json = {}) => ({ tag_name: build, published_at: `2026-12-${day}T00:00:00Z`, draft: false, html_url: `https://github.com/spheceo/edit/releases/tag/${build}`, body, ...more });
    const all = [
      release("nightly-4", "24", "", { draft: true, published_at: null }),
      release("nightly-1", "20", "Nightly build of Edit.\n\n- The first"),
      release("nightly-3", "23", "**2 changes**\n- a summary\n\n### #92\n- Censor bars stay\n\n### #93\n- Censor bars stay\n\n### Other changes\n- Links come in\n\n---\n- Nightly build of Edit.\n"),
      release("nightly-2", "22", "### Changes\r\n- Quicker\r\n\r\n---\r\nNightly build"),
    ];
    // Its key may be for issues alone: these anyone can read.
    answers["GET /repos/spheceo/edit/releases"] = (one) => (one.headers.has("authorization") ? new Response(null, { status: 403 }) : one.path.endsWith("page=1") ? all : []);
    const third = { build: "nightly-3", changes: ["Censor bars stay (#92, #93)", "Links come in"] };
    expect((await use("get_changelog")).builds).toMatchObject([third]);
    expect((await use("get_changelog", { to: "1" })).builds).toMatchObject([{ build: "nightly-1", changes: ["The first"] }]);
    expect((await use("get_changelog", { from: "nightly-1" })).builds).toMatchObject([third, { build: "nightly-2", changes: ["Quicker"] }]);
    expect((await use("get_changelog", { from: "nightly-3", to: "nightly-1" })).refused).toContain("swap");
    expect((await use("get_changelog", { to: "nightly-4" })).refused).toContain("The latest is nightly-3");

    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), update: { enabled: true, available: "nightly-3", phase: "idle" } });
    answers["POST /api/bots/update"] = () => ({ updating: true, build: "nightly-2", to: "nightly-3", now: "Updating" });
    expect(await use("update_computer", { computer: "Mac mini" })).toMatchObject({ updating: true, changes: [third] });
    // The update goes in whether or not GitHub answers.
    answers["GET /repos/spheceo/edit/releases"] = () => new Response(null, { status: 503 });
    expect(await use("update_computer", { computer: "Mac mini" })).toMatchObject({ updating: true, changes: null, changes_note: expect.stringContaining("get_changelog") });
    answers["POST /api/bots/update"] = () => ({ updating: false, build: "nightly-3", now: "It has the latest" });
    expect(await use("update_computer", { computer: "Mac mini" })).toEqual({ computer: "Mac mini", updating: false, build: "nightly-3", now: "It has the latest" });
  });

  it("quit and reopen a computer's Edit, one that hangs too, and only one that can", async () => {
    answers["POST /api/bots/restart"] = (one) => ({ restarting: true, now: one.body.now ? "Closing" : "Finishing first" });
    expect((await use("restart_computer", { computer: "Mac mini" })).refused).toContain("too old");
    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), restarts: true });
    expect(await use("restart_computer", { computer: "Mac mini" })).toEqual({ computer: "Mac mini", restarting: true, now: "Finishing first" });
    answers[`${MINI} GET /api/bots/computer`] = () => Response.json({ error: "it hangs" }, { status: 500 });
    expect(await use("restart_computer", { computer: "Mac mini", now: true })).toMatchObject({ now: "Closing" });
  });

  it("read and keep a channel's lessons without a project, on a computer whose Edit can", async () => {
    const lesson = (more: Json) => ({ lane: "edit", scope: "group", archived: false, shadowed: false, note: null, text: "Pins are red.", changed_by: "Jo", reason: "make pins red", ...more });
    answers["GET /api/host/lessons/ch-2"] = () => ({
      group: { key: "g", channels: [{ key: "ch-2", title: "Bodycam Files" }, { key: "ch-1", title: "The Fear Factory" }] },
      lessons: [lesson({ name: "pins" }), lesson({ name: "old", archived: true }), lesson({ name: "guide", lane: "script", note: "Writing an intro", text: "x".repeat(2_000) })],
    });
    answers["POST /api/bots/lessons/ch-2"] = (one) => (one.body.settled ? { said: "Changed pins (version 2)." } : Response.json({ error: "It contradicts maps." }, { status: 400 }));
    expect((await use("list_lessons", { channel: "Bodycam Files" })).refused).toContain("update_computer");
    expect((await use("save_lesson", { channel: "Bodycam Files", computer: "MacBook Pro", lesson: "pins", text: "x", person_said: "x" })).refused).toContain("too old");
    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), teaches: true });

    const all = await use("list_lessons", { channel: "bodycam" });
    expect(all).toMatchObject({ channel: "Bodycam Files", group: ["Bodycam Files", "The Fear Factory"], lessons: [{ lesson: "pins", about: "edit", kept_for: "group", text: "Pins are red." }, { lesson: "guide", about: "script", read_when: "Writing an intro", characters: 2_000 }] });
    expect(JSON.stringify(all)).not.toContain("Jo");
    expect((await use("list_lessons", { channel: "bodycam", lesson: "guide" })).lessons[0].text).toHaveLength(2_000);
    expect((await use("list_lessons", { channel: "bodycam", lesson: "old" })).refused).toContain("no lesson called old");

    const change = [{ old: "red", new: "blue" }];
    const wanted = { channel: "Bodycam Files", lesson: "pins", change, person_said: "make them blue" };
    expect((await use("save_lesson", wanted)).refused).toBe("It contradicts maps.");
    expect(await use("save_lesson", { ...wanted, settled: "yes, blue", for: "channel" })).toEqual({ channel: "Bodycam Files", about: "edit", lesson: "pins", now: "Changed pins (version 2)." });
    const kept = asked.filter((one) => one.path.startsWith("/api/bots/lessons/"));
    expect(kept.map((one) => one.host)).toEqual([MINI, MINI]);
    expect(kept[1].body).toEqual({ lane: "edit", name: "pins", reason: "make them blue", change, settled: "yes, blue", for: "channel" });
    expect((await use("save_lesson", { channel: "Bodycam Files", lesson: "pins", person_said: "x" })).refused).toContain("text");
  });

  it("name what's there now to a bot that listed the tools long ago", async () => {
    expect((await use("list_computers")).note).toContain("updates it there once");
    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), update: { enabled: true, available: "nightly-2", phase: "idle" } });
    expect((await use("list_computers")).note).toContain("newer Edit for Mac mini: update_computer");
    const latest = () => ({ ...live(20), update: { enabled: true, available: null, phase: "idle" } });
    answers[`${MINI} GET /api/bots/computer`] = latest;
    answers[`${BOOK} GET /api/bots/computer`] = latest;
    expect((await use("list_computers")).note).not.toContain("update_computer");
  });

  it("follows a script share across synced computers, including failure and recovery", async () => {
    const id = "script-302";
    const path = "/api/script/scripts/" + id;
    const work = "script:" + id;
    const url = "https://review.example.test/watch";
    const ready = { id, title: "Words", status: "ready", revision: 2, updatedAt: clock };
    const share = { sharing: { stage: "uploading the footage", progress: 0.31, startedAt: clock } };
    let mini: Json = ready;
    let book: Json = ready;
    answers[MINI + " GET " + path] = () => mini;
    answers[BOOK + " GET " + path] = () => book;
    answers["GET " + path + "/chat"] = () => [];
    answers["GET /api/host/scripts/" + id + "/feedback"] = () => ({ script: {}, notes: [] });
    answers["POST " + path + "/share"] = ({ host }) => {
      if (host === MINI) mini = { ...ready, ...share };
      else book = { ...ready, ...share };
      return { ...ready, ...share };
    };
    const status = use.bind(null, "get_status", { work });
    const start = use.bind(null, "share_for_review", { work });
    const notes = use.bind(null, "get_feedback", { work });
    const first = (await status()).computer;
    devices.reverse();
    expect((await status()).computer).toBe(first);
    // Only the mini has the local preview. It must keep winning even when the book answers first.
    mini = { ...ready, proxyPath: "/private/proxy.mp4" };
    const sharing = { computer: "Mac mini", state: "working", doing: [expect.stringContaining("uploading the footage")], progress: [{ percent: 31 }], problems: [] };
    expect(await start()).toMatchObject(sharing);
    expect(await status()).toMatchObject(sharing);
    expect(await notes()).toMatchObject({ ...sharing, review_link: null });
    expect(asked.filter((one) => one.method === "POST" && one.path.endsWith("/share")).map((one) => one.host)).toEqual([MINI]);
    mini = { ...ready, shareFailed: { at: clock + 1, error: "Preview has not synced." } };
    const failed = { computer: "Mac mini", state: "failed", problems: [{ why: "Preview has not synced." }] };
    expect(await status()).toMatchObject(failed);
    expect(await notes()).toMatchObject(failed);
    await tell({ id: "f1", work, what: "failed", text: "Preview has not synced." });
    const review = { url, version: 1, sharedAt: clock + 2 };
    await tell({ id: "s1", work, what: "finished", text: "Script shared.", review: url });
    answers["POST " + path + "/share"] = () => (mini = { ...ready, review });
    expect(await start()).toMatchObject({ review_link: url, now: "Shared." });
    expect(await status()).toMatchObject({ computer: "Mac mini", state: "idle", review_link: url, problems: [] });
    expect(await notes()).toMatchObject({ computer: "Mac mini", review_link: url });
    expect(await store.get("open:" + work)).toBeUndefined();
    expect((await use("recent_events", { kinds: ["script"] })).events).toMatchObject([
      { work, what: "failed", text: "Preview has not synced." },
      { work, what: "finished", review_link: url },
    ]);
    mini.shareFailed = { at: clock + 1, error: "Old refusal" };
    expect(await status()).toMatchObject({ state: "idle", problems: [] });
    // A later share and its failure take priority over an earlier successful link.
    book = { ...ready, review, sharing: { ...share.sharing, startedAt: clock + 3 } };
    expect(await status()).toMatchObject({ ...sharing, computer: "MacBook Pro" });
    book = { ...ready, review, shareFailed: { at: clock + 4, error: "Publish failed." } };
    expect(await status()).toMatchObject({ computer: "MacBook Pro", state: "failed", problems: [{ why: "Publish failed." }] });
    mini = { ...ready, revision: 3, updatedAt: clock + 5 };
    expect(await status()).toMatchObject({ computer: "Mac mini", state: "idle", review_link: null });
  });

  it("says which footage a written script lacks, when it's tried again and what keeps the script from being ready", async () => {
    const work = "script:words-326";
    const path = "/api/script/scripts/words-326";
    const link = "https://www.youtube.com/watch?v=bbbbbbbbbbb";
    const lacks = { id: "1", title: "The park", url: link, error: "YouTube is limiting downloads for now.", tries: 1, nextAt: clock + 60_000 };
    const ready = { id: "words-326", title: "Words", status: "ready", readiness: { state: "attention", reasons: ["The park has no footage."] } };
    let script: Json = { ...ready, missing: [lacks] };
    answers["GET " + path] = () => script;
    answers["GET " + path + "/chat"] = () => [];
    const status = use.bind(null, "get_status", { work });
    const why = "The park didn't come in: YouTube is limiting downloads for now.";
    const coming = await status();
    expect(coming).toMatchObject({ state: "retrying", not_ready: ["The park has no footage."], problems: [{ what: "footage", why, link, retries_at: new Date(clock + 60_000).toISOString() }] });
    expect(coming.problems[0]).not.toHaveProperty("fix");
    // Only a person can bring it in now: no time is promised.
    script = { ...ready, missing: [{ ...lacks, asked: true }] };
    expect(await status()).toMatchObject({ state: "idle", problems: [{ why, link, retries_at: null, fix: expect.stringContaining("send_message") }] });
    // A share's own state never hides it.
    script = { ...script, sharing: { stage: "uploading the footage", startedAt: clock } };
    expect(await status()).toMatchObject({ state: "working", problems: [{ why }] });
    script = { ...script, sharing: null, shareFailed: { at: clock, error: "Publish failed." } };
    expect(await status()).toMatchObject({ state: "failed", problems: [{ why: "Publish failed." }, { why }] });
    script = { ...ready, readiness: { state: "ready", reasons: [] } };
    const whole = await status();
    expect(whole).toMatchObject({ state: "idle", problems: [] });
    expect(whole).not.toHaveProperty("not_ready");
  });

  it("never promises a script review when its computer returns no progress or an error", async () => {
    const work = "script:missing";
    const path = "/api/script/scripts/missing";
    answers["GET " + path] = () => ({ status: "ready" });
    answers["POST " + path + "/share"] = () => ({ status: "ready" });
    expect((await use("share_for_review", { work })).refused).toContain("confirm");
    answers["POST " + path + "/share"] = () => ({ shareFailed: { error: "No playable preview." } });
    expect((await use("share_for_review", { work })).refused).toContain("No playable preview.");
  });

  it("lists a script's proposed rewrites and answers only the ones still waiting", async () => {
    const work = "script:words-306";
    const path = "/api/script/scripts/words-306";
    const proposal = (id: string) => ({ id, cutIn: `c-${id}`, before: "He was driving.", after: "He was in the car.", at: clock });
    let script: Json = { id: "words-306", status: "ready", title: "Words", revision: 7, proposals: [proposal("p1"), proposal("p2")] };
    answers["GET " + path] = () => script;
    answers["GET " + path + "/chat"] = () => [];
    answers["POST " + path + "/proposals"] = ({ body }) => (script = { ...script, revision: 8, proposals: script.proposals.filter((one: Json) => !body.proposals.includes(one.id)) });
    const decide = use.bind(null, "answer_proposals");
    const answer = (proposals: string[], say = "accept") => decide({ work, proposals, answer: say });
    const sent = () => asked.filter((one) => one.path === path + "/proposals").map((one) => one.body);
    expect(await use("get_status", { work })).toMatchObject({ proposals: 2, answer_with: "answer_proposals", pending_proposals: [{ id: "p1", before: "He was driving.", after: "He was in the car." }, { id: "p2" }] });
    // An Edit from before this says so, never that the person lacks permission.
    expect((await answer(["p1"])).refused).toContain("too old");
    for (const host of [MINI, BOOK]) answers[`${host} GET /api/bots/computer`] = () => ({ ...live(20), resolves: true });
    expect((await answer(["p1", "gone"])).refused).toContain("aren't waiting");
    expect((await answer([])).refused).toContain("ids");
    expect(sent()).toEqual([]);
    expect(await answer(["p1"])).toMatchObject({ accepted: 1, still_waiting: 1 });
    expect(await answer(["p2"], "reject")).toMatchObject({ rejected: 1, still_waiting: 0 });
    expect(sent()).toEqual([{ revision: 7, proposals: ["p1"], accept: true }, { revision: 8, proposals: ["p2"], accept: false }]);
    expect(await use("get_status", { work })).not.toHaveProperty("pending_proposals");
    expect((await use("answer_proposals", { work: `edit:${PROJECT}`, proposals: ["p1"], answer: "accept" })).refused).toContain("Only a script");
  });

  it("reports the import before a Kanban script starts writing, including delays, retries and decisions", async () => {
    const id = "script-1";
    clock = Date.now();
    const get = use.bind(null, "get_status", { work: "script:" + id });
    let script: Json = { id, title: "Cut", status: "processing", stage: "reading", firstBuild: { note: "" } };
    let progress: Json = { id, percent: 72, stage: "Checking speakers", movedAt: clock, startedAt: clock - 27 * 60_000 };
    answers["GET /api/script/scripts/" + id] = () => script;
    answers["GET /api/script/scripts/" + id + "/chat"] = () => [];
    answers["GET /api/script/progress"] = () => [{ id: "other", stage: "Private" }, progress];
    const active = await get();
    expect(active).toMatchObject({
      state: "working", stage: "processing", doing: ["Checking speakers (72%)"], problems: [],
      progress: [{ stage: "Checking speakers", percent: 72, at: new Date(clock).toISOString() }],
    });
    expect(JSON.stringify(active)).not.toContain("Private");
    progress.movedAt -= 5 * 60_000;
    expect(await get()).toMatchObject({ state: "working", problems: [{ what: "import", why: expect.stringContaining("No progress") }] });
    progress = { ...progress, queued: true, stage: "Queued", detail: "Second in line" };
    expect(await get()).toMatchObject({ state: "working", doing: ["Second in line"], problems: [] });
    progress = { id, detail: "Offline", stage: "Download", retryAt: clock + 4_000 };
    expect(await get()).toMatchObject({ state: "retrying", problems: [{ why: "Offline", retries_at: new Date(clock + 4_000).toISOString() }] });
    answers["GET /api/script/progress"] = () => [];
    expect(await get()).toMatchObject({ state: "working", doing: ["Importing footage"] });
    script = { id, status: "needs_choice", decision: { summary: "Which source?" } };
    expect(await get()).toMatchObject({ state: "needs_answer", asks: "Which source?" });
    script = { id, status: "writing", stage: "Narration" };
    expect(await get()).toMatchObject({ state: "working", doing: ["Narration"], problems: [] });
    script = { id, status: "error", error: "Missing footage" };
    expect(await get()).toMatchObject({ state: "failed", problems: [{ why: "Missing footage" }] });
  });

  it("start work from a card on Kanban, and say where work sits there and move it", async () => {
    const link = "https://kanban.spheceo.com/b/BoArD001/a-board?card=CaRd0001";
    const [board, list, review, card] = ["1", "2", "3", "4"].map((one) => one.repeat(24));
    env.TRELLO_API_KEY = "k";
    env.TRELLO_TOKEN = "t";
    let on = list;
    const attachment = "a".repeat(24), before = "b".repeat(24);
    const url = (id: string) => "https://trello.com/1/cards/" + card + "/attachments/" + id + "/";
    const preview = url(attachment) + "previews/" + "c".repeat(24) + "/download";
    const attachments = [
      { id: attachment, url: url(attachment) + "download/final.png", previews: [{ url: preview, width: 1280 }] },
      { id: before, url: url(before) + "download/first.png" },
    ];
    answers["trello.com"] = ({ path, headers }) => {
      expect(headers.get("authorization")).toContain('oauth_token="t"');
      const bytes = path === new URL(preview).pathname ? [1, 2, 3] : [4, 5, 6];
      return new Response(new Uint8Array(bytes), { headers: { "content-type": "image/png" } });
    };
    answers["POST /api/script/trello/card"] = () => ({ url: "https://trello.com/c/CaRd0001/12-a-case", name: "A case", lines: ["https://youtu.be/dQw4w9WgXcQ"], channel: "ch-2" });
    answers["GET /api/host/scripts"] = () => ({ scripts: [] });
    answers["POST /api/script/scripts/youtube"] = () => ({ id: "script-1" });
    expect(await use("start_work", { kind: "script", links: [link] })).toMatchObject({ work: "script:script-1" });
    // As Trello writes it, which an Edit from before Kanban's links reads too.
    expect(asked.find((one) => one.path === "/api/script/trello/card")?.body).toEqual({ link: "https://trello.com/c/CaRd0001" });
    expect((await use("start_work", { kind: "script", links: ["https://kanban.spheceo.com/b/BoArD001/a-board"] })).refused).toContain("whole board");

    answers["GET /api/host/scripts"] = () => ({ scripts: [{ id: "script-1", trello: "https://trello.com/c/CaRd0001/12-a-case", editProject: PROJECT }] });
    answers["api.trello.com"] = ({ method, path, body }) => {
      if (method === "PUT") on = body.idList;
      const place = { id: board, name: "Cases", shortLink: "BoArD001" };
      if (path.includes("/boards/")) return { ...place, lists: [{ id: list, name: "Scripting" }, { id: review, name: "In review" }], labels: [], members: [] };
      return { id: card, shortLink: "CaRd0001", name: "A case", idBoard: board, idList: on, board: place, desc: attachments[1].url, idAttachmentCover: attachment, attachments };
    };
    const admin = await token({ admin: true });
    for (const work of ["script:script-1", `edit:${PROJECT}`]) expect(await use("read_kanban", { work }, admin)).toMatchObject({ work, card: "A case", list: "Scripting" });
    expect(await use("read_kanban", { link }, admin)).toMatchObject({ cover: { id: attachment }, attached: [{ id: attachment }, { id: before, in_description: true }] });
    expect(asked.some((one) => one.host === "trello.com")).toBe(false);
    for (const args of [{ link }, { work: "script:script-1" }, { work: "edit:" + PROJECT }]) {
      const result = await use("read_kanban", { ...args, image: "cover" }, admin);
      expect(result).toContainEqual({ type: "image", data: "AQID", mimeType: "image/png" });
    }
    expect(await use("read_kanban", { link, image: before }, admin)).toContainEqual({ type: "image", data: "BAUG", mimeType: "image/png" });
    expect((await use("read_kanban", { link, image: "d".repeat(24) }, admin)).refused).toContain("No such picture");
    const original = answers["trello.com"];
    answers["trello.com"] = (request) => request.path.includes("/previews/") ? new Response("", { status: 404 }) : original(request);
    expect(await use("read_kanban", { link, image: "cover" }, admin)).toContainEqual({ type: "image", data: "BAUG", mimeType: "image/png" });
    answers["trello.com"] = () => new Response(new Uint8Array(4_000_001), { headers: { "content-type": "image/png" } });
    expect((await use("read_kanban", { link, image: before }, admin)).refused).toContain("too big");
    expect(await use("change_card", { work: `edit:${PROJECT}`, move_to: "in review" }, admin)).toMatchObject({ changed: ["moved to In review"], list: "In review" });
    // Neither the key nor a card goes to a person Kanban hasn't let in.
    asked = [];
    expect((await use("read_kanban", { link })).refused).toContain("You do not have permission");
    expect((await use("read_kanban", { link, image: "cover" })).refused).toContain("You do not have permission");
    expect(asked.some((one) => one.host === "api.trello.com" || one.host === "trello.com")).toBe(false);
    expect((await use("read_kanban", { work: "script:script-2" }, admin)).refused).toContain("wasn't made from a card");
  });

  it("say whether a review link has its full-quality video yet", async () => {
    const d1 = await local();
    try {
      const numbers = Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i] as const);
      await d1.db.batch(numbers.map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
      env.DB = d1.db;
      const work = `edit:${PROJECT}`;
      const admin = await token({ admin: true });
      answers["GET /api/host/projects/" + PROJECT + "/state"] = () => state();
      answers[`GET /api/projects/${PROJECT}/review`] = () => ({ url: "https://feedback.example/r/abc" });
      answers[`GET /api/host/projects/${PROJECT}/feedback`] = () => ({ notes: [] });
      const status = async (name = "get_status", bearer = admin): Promise<Json> => {
        const { result } = await rpc("tools/call", { name, arguments: { work } }, bearer);
        return JSON.parse(result.content[0].text);
      };
      const quality = async (name?: string, bearer?: string) => (await status(name, bearer)).full_quality;
      expect(await quality()).toBeUndefined();
      const folder = `edit/reviews/${PROJECT}/v1`;
      const languages = [{ code: "en", original: true }, { code: "es", key: `${folder}/es/video.mp4` }];
      const write = (path: string, args: Json) => answerOf(path, "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId: PROJECT, ...args });
      await write("reviews:publish", { title: "Cut", kind: "video", key: `${folder}/video.mp4`, meta: { languages } });
      const set = (meta: Json) => write("reviews:setMeta", { version: 1, meta });
      await set({ fullUpload: { folder, sent: 0, total: 2_400_000_000, at: clock, since: clock } });
      expect(await quality()).toEqual({ ready: false, state: "uploading", version: 1, shared_at: expect.any(String), megabytes: 2_400, since: new Date(clock).toISOString(), languages: { es: false } });
      await set({ fullUpload: { folder, sent: 550_000_000, total: 2_400_000_000, at: clock + 60_000, since: clock } });
      expect(await quality()).toMatchObject({
        state: "uploading", ready: false, since: new Date(clock).toISOString(), last_progress_at: new Date(clock + 60_000).toISOString(),
        sent_megabytes: 550, percent_sent: 22,
      });
      await set({ fullUpload: { folder, sent: 0, total: 9, at: clock + 60_001, failed: "the drive went away" } });
      expect(await quality()).toMatchObject({ ready: false, state: "failed", why: "the drive went away" });
      await set({ fullKey: `${folder}/full.mp4`, fullUpload: null });
      expect(await quality()).toMatchObject({ ready: true, state: "ready", version: 1 });
      expect(await quality()).not.toHaveProperty("replaced_the_one_before");
      const replacedAt = Date.now() + 5_000;
      await set({ replacedAt, exportRev: 884, made: "a1b2c3" });
      expect(await quality()).toMatchObject({ version: 1, export_revision: 884, timeline: "a1b2c3", shared_at: new Date(replacedAt).toISOString(), replaced_the_one_before: true });
      expect(await quality("get_feedback")).toMatchObject({ ready: true });
      const job = { project: PROJECT, kind: "clean", state: "failed", error: "out of space", updated_ms: replacedAt - 1 };
      answers["GET /api/host/jobs"] = () => ({ jobs: [job] });
      expect(await status()).toMatchObject({ state: "completed", problems: [], earlier_failures: [{ what: "clean", why: "out of space" }] });
      job.updated_ms = replacedAt + 1;
      expect(await status()).toMatchObject({ state: "failed", problems: [{ what: "clean" }] });
      job.updated_ms = replacedAt - 1;
      job.kind = "sync";
      expect(await status()).toMatchObject({ state: "failed" });
      job.kind = "import";
      answers["GET /api/host/jobs"] = () => ({ jobs: [{ ...job, state: "waiting", retry_at: replacedAt + 30_000 }] });
      expect(await status()).toMatchObject({ state: "retrying" });
      answers["GET /api/host/jobs"] = () => ({ jobs: [job] });
      // Cleared to save room long after: only the small copy is left.
      await set({ fullKey: null });
      expect(await status()).toMatchObject({ state: "failed" });
      clock = Date.now() + 60 * 60_000;
      vi.spyOn(Date, "now").mockImplementation(() => clock);
      const later = await token({ admin: true });
      expect(await quality("get_status", later)).toMatchObject({ ready: false, state: "none" });
    } finally {
      await d1.dispose();
    }
  }, 60_000);

  it("returns the edit check and forwards only the acknowledged version when asked to share again", async () => {
    const work = `edit:${PROJECT}`;
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state({});
    const path = `/api/projects/${PROJECT}/share`;
    answers[`POST ${path}`] = () => Response.json({ error: "0:31 · Source subtitles", review_check: "edit-key" }, { status: 409 });
    const denied = await use("share_for_review", { work });
    expect(denied.refused).toContain("0:31");
    expect(denied.refused).toContain("edit-key");
    answers[`POST ${path}`] = () => ({ started: true });
    expect(await use("share_for_review", { work, reviewed: "edit-key" })).toMatchObject({ work });
    expect(asked.filter((call) => call.path === path).map((call) => call.body)).toEqual([{}, { reviewed: "edit-key" }]);
  });

  it("say what an agent asked when it ended its turn, and the review link", async () => {
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state({ agent: { running: false, queued: 0, asks: "Which county is it?" } });
    answers[`GET /api/projects/${PROJECT}/review`] = () => ({ url: "https://feedback.example/r/abc" });
    expect(await use("get_status", { work: `edit:${PROJECT}` })).toMatchObject({ state: "needs_answer", asks: "Which county is it?", answer_with: "send_message", review_link: "https://feedback.example/r/abc" });
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state({ agent: { running: true, queued: 0 } });
    expect((await use("get_status", { work: `edit:${PROJECT}` })).state).toBe("working");
  });

  it("never call an edit idle by another computer's old copy when its own doesn't answer", async () => {
    const work = `edit:${PROJECT}`;
    answers[`${MINI} GET /api/host/projects/${PROJECT}/state`] = () => {
      throw new Error("no answer");
    };
    answers[`${BOOK} GET /api/host/projects/${PROJECT}/state`] = () => state({ lock: { cloud: true, here: false, holder: "Mac mini" } });
    expect(await use("get_status", { work })).toMatchObject({ state: "unreachable", computer: "Mac mini", why: expect.stringContaining("can't be reached"), review_link: null });
    // Nor is a message put on the old copy.
    expect((await use("send_message", { work, text: "Shorter" })).refused).toContain("is on Mac mini");
    expect(asked.some((one) => one.path.endsWith("/agent"))).toBe(false);
    // On nobody else's, and the cloud can't say whose it is.
    delete answers[`${BOOK} GET /api/host/projects/${PROJECT}/state`];
    expect((await use("get_status", { work })).state).toBe("unreachable");
    // Offline, with its lock not run out yet.
    answers[`${BOOK} GET /api/host/projects/${PROJECT}/state`] = () => state({ lock: { cloud: true, here: false, holder: "Mac mini" } });
    devices[0].online = false;
    expect(await use("get_status", { work })).toMatchObject({ state: "unreachable", why: "Mac mini is offline." });
    // Somebody else's computer has it: this one's copy is what there is.
    answers[`${BOOK} GET /api/host/projects/${PROJECT}/state`] = () => state({ lock: { cloud: true, here: false, holder: "A teammate's" } });
    expect((await use("get_status", { work })).state).toBe("idle");
  });

  it("give what a render has done, how fast and what's left", async () => {
    const saved = { what: "render", name: "map", done: 300, total: 900, unit: "frames", percent: 33, per_second: 10, eta_seconds: 60,
      run_id: "run-1", version: "v1", in_progress: 12, started_over: { times: 1, why: "encoder changed" } };
    const line = "rendering the map effect · 300 of 900 frames";
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state({ renders: line, progress: [{ ...saved, at: clock }] });
    expect(await use("get_status", { work: `edit:${PROJECT}` })).toMatchObject({
      state: "working", doing: [line], progress: [{ ...saved, at: new Date(clock).toISOString() }],
    });
  });

  it("lists storage on the named computer and requires a confirmed drive selection without paths", async () => {
    const path = "/api/bots/drives";
    answers[`GET ${path}`] = () => ({
      drives: [{ id: "d010203040506070", name: "Studio", external: true, selected: true, free: 260e9, total: 500e9 }],
      free: 260e9, selected: "Studio", connected: true, paused: null, moving_to: null,
    });
    expect(await use("list_drives", { computer: "mini" })).toMatchObject({
      computer: "Mac mini", selected: "Studio", free_gb: 260, connected: true,
      drives: [{ name: "Studio", id: "d010203040506070", selected: true, free_gb: 260, total_gb: 500 }],
    });
    const args = { computer: "mini", drive: "d010203040506070" };
    expect((await use("move_storage", args)).refused).toMatch(/confirm/i);
    expect((await use("move_storage", { ...args, drive: "/tmp/wrong", confirm: true })).refused).toBeTruthy();
    expect(asked.some((one) => one.method === "POST" && one.path === path)).toBe(false);
    answers[`POST ${path}`] = () => ({ now: "Restarting" });
    expect(await use("move_storage", { ...args, confirm: true })).toEqual({ computer: "Mac mini", now: "Restarting" });
    expect(asked.at(-1)).toMatchObject({ host: MINI, path, body: { drive: "d010203040506070", confirm: true } });
    answers[`GET ${path}`] = () => ({ selected: "Studio", connected: false, drives: [], free: null, paused: "Reconnect Studio" });
    expect(await use("list_drives", { computer: "mini" })).toMatchObject({ connected: false, free_gb: null, paused: "Reconnect Studio" });
  });

  it("see and free a computer's disk space, and only when asked", async () => {
    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), frees: true, storage: { free: 6_200_000_000, usable: 3_200_000_000, total: 245_000_000_000 } });
    answers["GET /api/bots/space"] = () => ({ free: 6_200_000_000, usable: 3_200_000_000, total: 245_000_000_000, held: 90e9, could_free: 41_260_000_000, projects: [{ work: "edit:p1", name: "A", bytes: 30e9, state: "idle", why: "opened 9 days ago" }] });
    answers["POST /api/bots/space"] = () => ({ freed: 41_260_000_000, free: 47_460_000_000 });
    const { computers } = await use("list_computers");
    expect(computers[0]).toMatchObject({ disk_free_gb: 6.2, disk_usable_gb: 3.2 });
    expect(computers[1]).not.toHaveProperty("disk_usable_gb");
    expect(await use("computer_storage", { computer: "mini" })).toEqual({ computer: "Mac mini", free_gb: 6.2, usable_gb: 3.2, total_gb: 245, edit_holds_gb: 90, could_free_gb: 41.3, projects: [{ work: "edit:p1", name: "A", state: "idle", why: "opened 9 days ago", gb: 30 }] });
    expect(asked.some((one) => one.method === "POST" && one.path === "/api/bots/space")).toBe(false);
    expect(await use("computer_storage", { computer: "mini", free_up: true })).toEqual({ computer: "Mac mini", freed_gb: 41.3, free_gb: 47.5 });
    const kept = "Edit could not verify the upload yet.";
    answers["GET /api/bots/space"] = () => ({ free: 6e9, could_free: 0, kept });
    answers["POST /api/bots/space"] = () => ({ free: 6e9, freed: 0, kept, held: [{ examples: ["private"] }] });
    expect(await use("computer_storage", { computer: "mini" })).toMatchObject({ could_free_gb: 0, kept });
    expect(await use("computer_storage", { computer: "mini", free_up: true })).toEqual({ computer: "Mac mini", freed_gb: 0, free_gb: 6, kept });
    // One finished edit alone, on an Edit that knows how: an older one would free everything.
    const one = { computer: "mini", free_up: true, work: `edit:${PROJECT}` };
    expect((await use("computer_storage", one)).refused).toContain("too old to free up one edit");
    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), frees: true, frees_one: true });
    answers["POST /api/bots/space"] = () => ({ freed: 20e9, files: 40, free: 26.2e9, kept: "2 of its files stay: 2 not uploaded yet", held: [] });
    expect(await use("computer_storage", one)).toEqual({ computer: "Mac mini", work: `edit:${PROJECT}`, freed_gb: 20, free_gb: 26.2, kept: "2 of its files stay: 2 not uploaded yet" });
    expect(asked.at(-1)).toMatchObject({ path: "/api/bots/space", body: { project: PROJECT } });
    expect((await use("computer_storage", { ...one, free_up: false })).refused).toContain("free_up: true");
    expect((await use("computer_storage", { computer: "book" })).refused).toContain("too old");
  });

  describe("work that stays where it is (#333)", () => {
    const work = `edit:${PROJECT}`;
    const at = `/api/projects/${PROJECT}`;
    let d1: Awaited<ReturnType<typeof local>>;
    let mini: Json, book: Json;
    const posts = () => asked.filter((one) => one.method !== "GET").map((one) => [one.host, one.path.replace(at, ""), one.body?.text ?? one.body?.over]);
    /** The cloud's record: who saved the edit last, and when. */
    const savedBy = async (name: string, when = clock - 60_000) => {
      await d1.db.prepare('DELETE FROM "editProjects"').bind().run();
      await d1.db.prepare(`INSERT INTO "editProjects" ("_id", "_creationTime", "projectId", "name", "rev", "body", "bodySize", "updatedAt", "updatedBy", "summary") VALUES ('p', 1, ?, 'Secret Case', 9, 'b', 1, ?, ?, '{}')`).bind(PROJECT, when, `${name} #0123456789ab`).run();
    };
    const call = (name: string, args: Json = {}) => token({ admin: true }).then((bearer) => use(name, { work, ...args }, bearer));

    beforeEach(async () => {
      d1 = await local();
      await d1.db.batch(Object.keys(SCHEMA.tables).map((name, i) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, name === "_storage" ? 540 : 10_001 + i)));
      env.DB = d1.db;
      // The mini was paused and has let go of its lock. The book opened it once.
      const resting = (paused: boolean) => state({ agent: { running: false, queued: 0, paused }, lock: { cloud: true, here: false, holder: null } });
      [mini, book] = [resting(true), resting(false)];
      answers[`${MINI} GET /api/host/projects/${PROJECT}/state`] = () => mini;
      answers[`${BOOK} GET /api/host/projects/${PROJECT}/state`] = () => book;
      answers[`GET /api/host/projects/${PROJECT}/chat`] = () => ({ messages: [] });
      answers[`GET ${at}/agent`] = () => ({ queue: [] });
      for (const path of ["agent", "agent/stop", "agent/resume", "cloud/release", "cloud/take"]) answers[`POST ${at}/${path}`] = () => ({ ok: true });
      answers[`POST ${at}/agent/pause`] = (one) => ({ ok: true, paused: one.body.over !== true, first: null });
      await savedBy("Mac mini");
    }, 60_000);
    afterEach(() => d1.dispose());

    it("is found on the computer that saved it last, whichever answers first, and resumed there", async () => {
      for (let turn = 0; turn < 2; turn++) {
        expect(await call("get_status")).toMatchObject({ state: "paused", computer: "Mac mini" });
        devices.reverse();
      }
      expect(await call("control_work", { action: "resume" })).toMatchObject({ computer: "Mac mini", now: "going again" });
      expect(posts()).toEqual([[MINI, "/agent/resume", undefined]]);
      // Messages wait for it, and say so.
      answers[`POST ${at}/agent`] = () => ({ ok: true, queued: { id: "q1" } });
      expect(await call("send_message", { text: "Slower", how: "steer" })).toMatchObject({ computer: "Mac mini", now: expect.stringContaining("paused") });
      expect(posts().at(-1)).toEqual([MINI, "/agent", "Slower"]);
    });

    it("waits for its computer when that's offline: nothing is brought elsewhere by a message, a resume or a look", async () => {
      devices[0].online = false;
      expect(await call("get_status")).toMatchObject({ state: "unreachable", computer: "Mac mini", why: "Mac mini is offline.", note: expect.stringContaining("move_work") });
      for (const [name, args] of [["send_message", { text: "Go on" }], ["control_work", { action: "resume" }], ["export_video", {}], ["share_for_review", {}], ["change_channel", { channel: "bodycam" }], ["rename_work", { name: "x" }]] as const) {
        const { refused } = await call(name, args);
        expect(refused, name).toContain("is on Mac mini");
        expect(refused, name).toContain("Nothing was changed");
      }
      // Nor by naming the other computer.
      expect((await call("send_message", { text: "Go on", computer: "MacBook Pro" })).refused).toContain("is on Mac mini, not MacBook Pro");
      expect(posts()).toEqual([]);
      // What it saved can still be looked at, as that.
      answers[`GET /api/host/projects/${PROJECT}/feedback`] = () => ({ notes: [] });
      const [notes, said] = await call("get_feedback");
      expect(JSON.parse(notes.text)).toMatchObject({ work });
      expect(said.text).toContain("is on Mac mini, which can't be asked now");
      // Back online, it's there still, though the other copy was just refreshed.
      devices[0].online = true;
      expect(await call("control_work", { action: "resume" })).toMatchObject({ computer: "Mac mini" });
    });

    it("isn't moved by naming a computer, and a link's own computer is where it's paused", async () => {
      expect((await call("control_work", { action: "pause", computer: "MacBook Pro" })).refused).toContain("is on Mac mini, not MacBook Pro");
      expect(posts()).toEqual([]);
      // Saved on the book since: it's there, and the pause on the mini is told of.
      await savedBy("MacBook Pro");
      expect(await call("get_status")).toMatchObject({ computer: "MacBook Pro", state: "idle", paused_on: ["Mac mini"] });
      expect(await call("get_status", { work: `https://edit.spheceo.com/p/${PROJECT}?machine=machine-mini` })).toMatchObject({ computer: "Mac mini", state: "paused" });
      // A resume goes to what's paused, with or without the link; to the other only to say it isn't.
      for (const args of [{}, { computer: "Mac mini" }, { work: `https://edit.spheceo.com/p/${PROJECT}?machine=machine-mini` }]) expect(await call("control_work", { action: "resume", ...args })).toMatchObject({ computer: "Mac mini" });
      expect((await call("control_work", { action: "resume", computer: "MacBook Pro" })).refused).toContain("isn't paused: it's on MacBook Pro");
      mini.agent.paused = false;
      expect((await call("control_work", { action: "resume" })).refused).toContain("isn't paused: it's on MacBook Pro");
    });

    it("moves paused, with its messages, and is known to be there from then on", async () => {
      answers[`GET ${at}/agent`] = () => ({ queue: [{ id: "q1", text: "And make it blue" }] });
      expect(await call("move_work", { to: "MacBook Pro" })).toMatchObject({ from: "Mac mini", computer: "MacBook Pro", paused: true, carrying_on: false });
      expect(posts()).toEqual([
        [MINI, "/agent/stop", undefined],
        [MINI, "/agent/pause", true],
        [MINI, "/cloud/release", undefined],
        [BOOK, "/cloud/take", undefined],
        [BOOK, "/agent/pause", undefined],
        [BOOK, "/agent", "And make it blue"],
      ]);
      // Nothing was saved there yet: the cloud still names the mini.
      expect(await call("get_status")).toMatchObject({ computer: "MacBook Pro" });
      expect((await call("list_work", { work: undefined })).work).toMatchObject([{ work, on: "MacBook Pro" }]);
      // Worked on at the mini again later.
      await savedBy("Mac mini", clock + 1);
      expect(await call("get_status")).toMatchObject({ computer: "Mac mini" });
    });

    it("stays paused where it was when it can't be moved", async () => {
      answers[`POST ${at}/cloud/take`] = () => Response.json({ error: "no room" }, { status: 409 });
      expect((await call("move_work")).refused).toContain("stays on Mac mini: no room");
      expect(posts().at(-1)).toEqual([MINI, "/agent/pause", undefined]);
      expect(await call("get_status")).toMatchObject({ computer: "Mac mini", state: "paused" });
    });

    it("moves off a computer that's offline only when asked, and never one still at work", async () => {
      devices[0].online = false;
      book.lock.holder = "Mac mini";
      expect((await call("move_work")).refused).toContain("Try again in a few minutes");
      book.lock.holder = null;
      expect(await call("move_work")).toMatchObject({ from: "Mac mini", computer: "MacBook Pro", note: expect.stringContaining("stays on Mac mini") });
      expect(posts()).toEqual([[BOOK, "/cloud/take", undefined]]);
      expect(await call("get_status")).toMatchObject({ computer: "MacBook Pro" });
    });

    it("hands over a first message that hasn't gone, or stays", async () => {
      mini.agent = { running: false, queued: 0, paused: false, first: { why: "waiting" } };
      answers[`POST ${at}/first-prompt`] = () => ({ ok: true });
      answers[`POST ${at}/agent/pause`] = () => ({ ok: true, paused: false, first: "Start the editing workflow." });
      expect((await call("move_work")).refused).toContain("too old to hand that over");
      expect(posts()).toEqual([]);
      answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), resumes: true });
      expect(await call("move_work")).toMatchObject({ computer: "MacBook Pro" });
      expect(posts().at(-1)).toEqual([BOOK, "/first-prompt", "Start the editing workflow."]);
    });
  });

  it("rename an edit or a script where it is, once its Edit can (#330), and take up a script's stopped import", async () => {
    const script = "/api/script/scripts/script-9";
    answers[`${MINI} GET /api/host/projects/${PROJECT}/state`] = () => state();
    answers[`${MINI} GET ${script}`] = () => ({ id: "script-9", title: "Old", status: "processing", stoppedAt: 5, edit: { project: PROJECT } });
    answers[`PUT /api/projects/${PROJECT}/name`] = () => ({ rev: 2 });
    answers[`PUT ${script}/title`] = () => ({});
    answers[`POST ${script}/resume`] = () => ({});
    expect((await use("rename_work", { work: `edit:${PROJECT}`, name: "New" })).refused).toContain("too old");
    expect((await use("control_work", { work: "script:script-9", action: "resume" })).refused).toContain("too old");
    answers[`${MINI} GET /api/bots/computer`] = () => ({ ...live(20), renames: true, resumes: true });
    expect(await use("rename_work", { work: `edit:${PROJECT}`, name: "New" })).toMatchObject({ computer: "Mac mini", name: "New", was: "Secret Case" });
    expect(await use("rename_work", { work: "script:script-9", name: "New" })).toMatchObject({ was: "Old", next: expect.stringContaining(`edit:${PROJECT}`) });
    expect(await use("control_work", { work: "script:script-9", action: "resume" })).toMatchObject({ now: "going again" });
    expect(asked.filter((one) => ["PUT", "POST"].includes(one.method)).map((one) => [one.host, one.path, one.body])).toEqual([
      [MINI, `/api/projects/${PROJECT}/name`, { name: "New" }],
      [MINI, `${script}/title`, { title: "New" }],
      [MINI, `${script}/resume`, { kind: "retry" }],
    ]);
    expect((await use("rename_work", { work: "idea:one", name: "New" })).refused).toContain("Only an edit or a script");
  });

  it("start an edit from a script's document on the freest computer, for the channel named and never the one used last", async () => {
    answers["POST /api/scripts/preview"] = () => ({ title: "A Doc" });
    answers["POST /api/projects"] = () => ({ rev: 1, project: { id: PROJECT } });
    answers[`POST /api/projects/${PROJECT}/script`] = () => ({});
    answers[`POST /api/projects/${PROJECT}/first-prompt`] = () => ({});
    const wanted = { kind: "edit", links: ["https://docs.google.com/document/d/abc"], instructions: "Keep it short" };
    const { refused } = await use("start_work", wanted);
    for (const said of ["Nothing was started", "Bodycam Files", "The Fear Factory"]) expect(refused).toContain(said);
    expect(asked.some((one) => one.method === "POST")).toBe(false);
    const made = await use("start_work", { ...wanted, channel: "bodycam" });
    expect(made).toMatchObject({ work: `edit:${PROJECT}`, computer: "MacBook Pro", channel: "Bodycam Files" });
    const posts = asked.filter((one) => one.method === "POST");
    expect(posts.every((one) => one.host === BOOK)).toBe(true);
    expect(posts.map((one) => one.body)).toEqual([{ url: "https://docs.google.com/document/d/abc" }, { name: "A Doc", channel: "ch-2" }, { url: "https://docs.google.com/document/d/abc" }, { text: "Start the editing workflow.\n\nKeep it short" }]);
  });

  it("ask which channel a card is for when its board doesn't say, never the one used last, and change it afterwards", async () => {
    const card = "https://trello.com/c/CaRd0001";
    let read: Json = { url: card, name: "A case", lines: ["https://youtu.be/dQw4w9WgXcQ"], channel: null, boardName: "Bodycam", listName: "To do" };
    answers["POST /api/script/trello/card"] = () => read;
    answers["GET /api/host/scripts"] = () => ({ scripts: [] });
    answers["POST /api/script/scripts/youtube"] = () => ({ id: "script-9" });
    for (const kind of ["script", "edit"]) {
      const { refused } = await use("start_work", { kind, links: [card] });
      for (const said of ["Nothing was started", "on the board Bodycam, list To do", "Bodycam Files", "The Fear Factory"]) expect(refused).toContain(said);
    }
    const made = () => asked.filter((one) => one.path === "/api/script/scripts/youtube").map((one) => one.body.channel);
    expect(made()).toEqual([]);
    expect(await use("start_work", { kind: "script", links: [card], channel: "fear factory" })).toMatchObject({ channel: "The Fear Factory" });
    // One the card does say is used.
    read = { ...read, channel: "ch-2" };
    expect(await use("start_work", { kind: "script", links: [card] })).toMatchObject({ channel: "Bodycam Files" });
    expect(made()).toEqual([expect.not.stringMatching(/^ch-2$/u), "ch-2"]);

    const work = "script:script-9";
    answers["GET /api/script/scripts/script-9"] = () => ({ id: "script-9", status: "ready", edit: { project: PROJECT } });
    answers["POST /api/script/scripts/script-9/channel"] = () => ({ channel: "ch-2" });
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state({});
    answers[`POST /api/channels/ch-2/projects/${PROJECT}`] = () => ({ project: { id: PROJECT } });
    expect((await use("change_channel", { work, channel: "bodycam" })).refused).toContain("too old");
    for (const host of [MINI, BOOK]) answers[`${host} GET /api/bots/computer`] = () => ({ ...live(20), moves_channels: true });
    expect(await use("change_channel", { work, channel: "bodycam" })).toMatchObject({ work, channel: "Bodycam Files", next: expect.stringContaining(`edit:${PROJECT}`) });
    expect(asked.find((one) => one.path.endsWith("/script-9/channel"))?.body).toEqual({ channel: "ch-2" });
    expect(await use("change_channel", { work: `edit:${PROJECT}`, channel: "bodycam" })).toMatchObject({ channel: "Bodycam Files" });
    expect(asked.some((one) => one.path === `/api/channels/ch-2/projects/${PROJECT}`)).toBe(true);
    expect((await use("change_channel", { work, channel: "nobody's" })).refused).toContain("no channel called");
    expect((await use("change_channel", { work: "idea:one", channel: "bodycam" })).refused).toContain("Only an edit's or a script's");
  });

  it("make nothing from a document that can't be read", async () => {
    answers["POST /api/scripts/preview"] = () => Response.json({ error: "That Doc isn't shared." }, { status: 400 });
    expect((await use("start_work", { kind: "edit", channel: "bodycam", links: ["https://docs.google.com/document/d/abc"] })).refused).toBe("That Doc isn't shared.");
    expect(asked.some((one) => one.path === "/api/projects")).toBe(false);
  });

  it("start an edit from a video by way of its script", async () => {
    answers["POST /api/script/scripts/youtube"] = () => ({ id: "6f1c2a9e-1" });
    answers["POST /api/script/scripts/6f1c2a9e-1/auto-edit"] = () => ({ ok: true });
    const made = await use("start_work", { kind: "edit", links: ["https://www.youtube.com/watch?v=abc"], channel: "fear factory", computer: "mini" });
    expect(made).toMatchObject({ work: "script:6f1c2a9e-1", computer: "Mac mini", channel: "The Fear Factory" });
    expect(asked.at(-1)?.body).toMatchObject({ start: true });
  });

  it("pass on what the person may not do as the computer said it, and try nothing else", async () => {
    answers["POST /api/projects"] = () => Response.json({ error: "This channel isn't yours." }, { status: 403 });
    const before = "POST /api/projects";
    expect((await use("start_work", { kind: "edit", channel: "bodycam", instructions: "Make something" })).refused).toBe("You do not have permission: This channel isn't yours.");
    expect(asked.filter((one) => `${one.method} ${one.path}` === before)).toHaveLength(1);
  });

  it("have no way to sign out, delete or change people, and take no arguments they don't name", async () => {
    const { tools } = (await rpc("tools/list")).result;
    expect(tools.map((one: Json) => one.name).filter((name: string) => /delete|sign|forget|archive|person|people|remove|setting/u.test(name))).toEqual([]);
    expect((await rpc("tools/call", { name: "delete_project", arguments: {} })).error.code).toBe(-32602);
    expect((await use("send_message", { work: `edit:${PROJECT}`, text: "hi", model: "x" })).refused).toContain("takes no model");
    for (const work of ["edit:../../account", "edit:a/b", "edit:p1?x=1", "channel:abc", "https://evil.example/p/p123"]) expect((await use("get_status", { work })).refused, work).toContain("isn't a piece of work");
  });

  it("queue a message, or steer with it", async () => {
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state({ agent: { running: true } });
    answers[`${BOOK} GET /api/host/projects/${PROJECT}/state`] = () => Response.json({ error: "no such project" }, { status: 404 });
    answers[`POST /api/projects/${PROJECT}/agent`] = () => ({ ok: true, queued: { id: "q1" } });
    answers[`POST /api/projects/${PROJECT}/agent/queue/q1/steer`] = () => ({ ok: true });
    expect((await use("send_message", { work: `edit:${PROJECT}`, text: "Slower" })).now).toContain("Queued");
    expect(asked.some((one) => one.path.endsWith("/steer"))).toBe(false);
    expect((await use("send_message", { work: `https://edit.spheceo.com/p/${PROJECT}?machine=x`, text: "Slower", how: "steer" })).now).toContain("now");
    expect(asked.at(-1)).toMatchObject({ host: MINI, path: `/api/projects/${PROJECT}/agent/queue/q1/steer` });
  });

  it("say what's wrong and when Edit tries again", async () => {
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state();
    answers[`GET /api/host/projects/${PROJECT}/chat`] = () => ({ messages: [{ at: clock, who: "agent", text: "Laid out." }] });
    answers["GET /api/host/jobs"] = () => ({ jobs: [{ key: "k", kind: "export", project: PROJECT, state: "waiting", why: "the network is down", retry_at: clock + 60_000 }] });
    expect(await use("get_status", { work: `edit:${PROJECT}` })).toMatchObject({ state: "retrying", problems: [{ why: "the network is down", retries_at: "2026-12-22T12:01:00.000Z" }], last_reply: { text: "Laid out." } });
  });

  it("read a long reply whole, and count what one read can't carry", async () => {
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state();
    const long = "a".repeat(9_000);
    answers[`GET /api/host/projects/${PROJECT}/chat`] = () => ({ messages: [{ at: clock, who: "agent", text: "b".repeat(55_000) }, { at: clock, who: "person", text: "Audit it" }, { at: clock, who: "agent", text: long }] });
    const read = await use("read_conversation", { work: `edit:${PROJECT}` });
    expect(read.messages.map((one: Json) => one.text)).toEqual(["Audit it", long]);
    expect(read.earlier).toBe(1);
    expect((await use("get_status", { work: `edit:${PROJECT}` })).last_reply).toMatchObject({ cut: true, rest: "read_conversation has the whole reply" });
    // One reply longer than a read still comes whole.
    answers[`GET /api/host/projects/${PROJECT}/chat`] = () => ({ messages: [{ at: clock, who: "agent", text: "c".repeat(80_000) }] });
    expect((await use("read_conversation", { work: `edit:${PROJECT}` })).messages[0].text).toHaveLength(80_000);
  });

  it("show frames as pictures and clips as links through this server", async () => {
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state();
    answers[`GET /api/bots/projects/${PROJECT}/frame`] = () => new Response(new Uint8Array([1, 2, 3]), { headers: { "content-type": "image/jpeg", "x-edit-length": "90.0" } });
    expect(await use("get_frames", { work: `edit:${PROJECT}`, at: [12.5] })).toEqual([{ type: "text", text: "At 12.5 s of 90.0 s" }, { type: "image", data: "AQID", mimeType: "image/jpeg" }]);
    const ticket = "t".repeat(43);
    answers[`POST /api/bots/projects/${PROJECT}/clip`] = () => ({ file: `${ticket}/clip.mp4`, kind: "video", bytes: 1_000_000, start: 1, end: 5 });
    const clip = await use("get_clip", { work: `edit:${PROJECT}`, start: 1, end: 5 });
    expect(clip.url).toMatch(new RegExp(`^https://edit.spheceo.com/files/00000000000000(aa|bb)/${ticket}/clip.mp4$`, "u"));
    answers[`GET /files/${ticket}/clip.mp4`] = (one) => new Response("bytes", { status: 206, headers: { "content-type": "video/mp4", "content-range": String(one.headers.get("range")), "set-cookie": "x" } });
    const file = await bots(new Request(clip.url, { headers: { range: "bytes=0-4", authorization: "Bearer x" } }), new URL(clip.url), env, send);
    expect([file.status, file.headers.get("content-range"), file.headers.get("set-cookie")]).toEqual([206, "bytes=0-4", null]);
    expect(asked.at(-1)?.headers.get("authorization")).toBeNull();
    for (const path of ["/files/evil/x/clip.mp4", `/files/00000000000000aa/${ticket}/../../api/projects`, `/files/00000000000000aa/${ticket}/project.json`]) expect((await bots(new Request(`https://edit.spheceo.com${path}`), new URL(`https://edit.spheceo.com${path}`), env, send)).status).toBe(404);
  });

  it("show a script as its review link plays it: a stretch, or a cut-in with the footage before it", async () => {
    const work = "script:words-306";
    const path = "/api/bots/scripts/words-306";
    answers["GET /api/script/scripts/words-306"] = () => ({ id: "words-306", status: "ready", title: "Words" });
    const shown = [{ at: 0, footage: "10:27–10:31" }, { at: 4.5, cut_in: 1, words: "He said he was home." }];
    answers[`POST ${path}/clip`] = () => ({ file: `${"t".repeat(43)}/clip.mp4`, kind: "video", bytes: 1_000_000, start: 0, end: 60, seconds: 52, script: shown });
    answers[`GET ${path}/frame`] = () => new Response(new Uint8Array([1, 2, 3]), { headers: { "content-type": "image/jpeg", "x-edit-length": "900.0" } });
    // An Edit from before this says so, never that the person lacks permission.
    for (const [name, asks] of [["get_clip", { start: 0, end: 60 }], ["get_frames", { at: [5] }]] as const) expect((await use(name, { work, ...asks })).refused).toContain("too old");
    for (const host of [MINI, BOOK]) answers[`${host} GET /api/bots/computer`] = () => ({ ...live(20), plays_scripts: true });
    const clip = await use("get_clip", { work, start: 0, end: 60 });
    expect(clip).toMatchObject({ seconds: 52, script: shown });
    expect(clip.url).toContain("/clip.mp4");
    expect(asked.at(-1)).toMatchObject({ path: `${path}/clip`, body: { start: 0, end: 60, kind: "video", captions: true, cut_ins: true } });
    await use("get_clip", { work, cut_in: 3, captions: false });
    expect(asked.at(-1)?.body).toEqual({ cut_in: 3, kind: "video", captions: false, cut_ins: true });
    await use("get_clip", { work, start: 0, end: 120, cut_ins: false });
    expect(asked.at(-1)?.body).toEqual({ start: 0, end: 120, kind: "video", captions: true, cut_ins: false });
    expect(await use("get_frames", { work, at: [5] })).toEqual([{ type: "text", text: "At 5 s of 900.0 s" }, { type: "image", data: "AQID", mimeType: "image/jpeg" }]);
    expect((await use("get_clip", { work, start: 0 })).refused).toContain("cut-in");
    expect((await use("get_clip", { work: `edit:${PROJECT}`, cut_in: 1 })).refused).toContain("Only a script");
    expect((await use("get_frames", { work: "idea:words-306", at: [5] })).refused).toContain("no pictures");
  });

  // Asked for the cut-ins without the footage, a bot could only cut videos of them.
  it("read a script as text: its cut-ins' words and the footage's timestamps", async () => {
    const work = "script:words-306";
    answers["GET /api/script/scripts/words-306"] = () => ({ id: "words-306", status: "ready", title: "Words" });
    answers["GET /api/host/scripts/words-306/outline"] = () => ({ title: "Words", items: [
      { kind: "cut-in", narration: "" },
      { kind: "clip", range: "10:27–10:31", durationMs: 4000, words: "I was home." },
      { kind: "cut-in", narration: "He said he was home.", proposal: { id: "p1", after: "He claimed he was home." } },
      { kind: "clip", durationMs: 2000, words: "Yes." },
    ] });
    expect(await use("read_script", { work })).toEqual({ work, title: "Words", script: [{ footage: "10:27–10:31" }, { cut_in: 2, words: "He said he was home.", proposed: "He claimed he was home." }, { footage: "2 s" }] });
    expect((await use("read_script", { work, said: true })).script[0]).toEqual({ footage: "10:27–10:31", said: "I was home." });
    expect((await use("read_script", { work: `edit:${PROJECT}` })).refused).toContain("isn't a script");
  });

  it("review an edit: its timeline, and its shots and sound up close", async () => {
    const work = `edit:${PROJECT}`;
    const path = `/api/bots/projects/${PROJECT}`;
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state();
    const timeline = { length: 60, start: 10, end: 60, rows: [{ id: "c9", kind: "sound_effect", at: 9.6, lands_on: { at: 10, starts_off: -0.4 } }], problems: [] };
    answers[`GET ${path}/timeline`] = () => timeline;
    answers[`POST ${path}/look`] = () => ({ text: "1. 0.0–4.0s", pictures: [{ data: "AQID", mime: "image/jpeg" }] });
    expect((await use("get_timeline", { work })).refused).toContain("too old");
    for (const host of [MINI, BOOK]) answers[`${host} GET /api/bots/computer`] = () => ({ ...live(20), reviews_edits: true });
    expect(await use("get_timeline", { work, start: 10, only: ["music", "sound_effect"] })).toEqual(timeline);
    expect(asked.at(-1)?.path).toContain(`${path}/timeline`);
    expect(await use("look_closely", { work, look: "shots", start: 0, end: 60 })).toEqual([{ type: "text", text: "1. 0.0–4.0s" }, { type: "image", data: "AQID", mimeType: "image/jpeg" }]);
    expect(asked.at(-1)).toMatchObject({ path: `${path}/look`, body: { kind: "shots", start: 0, end: 60 } });
    expect((await use("get_timeline", { work: "script:words-306" })).refused).toContain("Only edits");
  });

  it("move work: stopped and let go there, taken here, with what was queued", async () => {
    answers[`${MINI} GET /api/host/projects/${PROJECT}/state`] = () => state({ agent: { running: true } });
    answers[`GET /api/projects/${PROJECT}/agent`] = () => ({ queue: [{ id: "q1", text: "And make it blue" }] });
    for (const path of ["agent/stop", "cloud/release", "cloud/take", "agent"]) answers[`POST /api/projects/${PROJECT}/${path}`] = () => ({ ok: true });
    expect(await use("move_work", { work: `edit:${PROJECT}` })).toMatchObject({ from: "Mac mini", computer: "MacBook Pro", carrying_on: true });
    expect(asked.filter((one) => one.method === "POST").map((one) => [one.host, one.path.split(PROJECT)[1], one.body?.text])).toEqual([
      [MINI, "/agent/stop", undefined],
      [MINI, "/cloud/release", undefined],
      [BOOK, "/cloud/take", undefined],
      [BOOK, "/agent", "Carry on with the work where it stopped on the other computer."],
      [BOOK, "/agent", "And make it blue"],
    ]);
  });

  it("leave work where it is, going, when it can't be moved", async () => {
    answers[`${MINI} GET /api/host/projects/${PROJECT}/state`] = () => state({ agent: { running: true } });
    answers[`GET /api/projects/${PROJECT}/agent`] = () => ({ queue: [] });
    answers[`POST /api/projects/${PROJECT}/agent/stop`] = () => ({ ok: true });
    answers[`POST /api/projects/${PROJECT}/agent`] = () => ({ ok: true });
    answers[`POST /api/projects/${PROJECT}/cloud/release`] = () => Response.json({ error: "an import runs on it here" }, { status: 409 });
    expect((await use("move_work", { work: `edit:${PROJECT}` })).refused).toContain("stays on Mac mini");
    expect(asked.at(-1)).toMatchObject({ host: MINI, path: `/api/projects/${PROJECT}/agent` });
  });

  it("say so when nothing is online, or a computer went", async () => {
    answers[`${MINI} POST /api/projects`] = () => new Response("bad gateway", { status: 530 });
    expect((await use("start_work", { kind: "edit", instructions: "x", computer: "Mac mini", channel: "bodycam" })).refused).toContain("can't be reached");
    devices = devices.map((one) => ({ ...one, online: false }));
    expect((await use("list_channels")).refused).toContain("None of your computers is online");
  });

  it("say the bot is on another account, not that computers are offline, when it has none (#307)", async () => {
    devices = [];
    expect((await use("list_computers")).note).toContain("has no computers");
    for (const [name, given] of [["list_channels", {}], ["list_work", {}], ["get_status", { work: `edit:${PROJECT}` }], ["start_work", { kind: "edit", instructions: "x", computer: "Mac mini", channel: "bodycam" }]] as const) {
      const { refused } = await use(name, given);
      expect(refused, name).toContain("connect it again, choosing the account");
      expect(refused, name).not.toContain("None of your computers is online");
    }
  });
});

describe("problems", () => {
  it("say nothing private in public", () => {
    const given = 'Export of "Secret Case" on /Users/jo/Movies/x.mp4 failed for jo@example.com, see https://x.example/a?k=1 and https://edit.spheceo.com/p/p123?machine=abc. Ask @someone. 10.0.0.4';
    expect(publicly(given, ["Secret Case"])).toBe('Export of "[name]" on [path] failed for [email], see [link] and edit:p123 Ask @​someone. [address]');
  });

  it("are new issues once, then comments on the open one", async () => {
    answers[`GET /api/host/projects/${PROJECT}/state`] = () => state();
    answers["POST /api/bots/diagnostics"] = () => ({ report: "r-12" });
    answers["GET /repos/spheceo/edit/issues"] = () => [];
    answers["POST /repos/spheceo/edit/issues"] = () => ({ number: 7, html_url: "https://github.com/spheceo/edit/issues/7" });
    const problem = { title: "Export of Secret Case stops at 90%", what: "Secret Case never finished.", work: `edit:${PROJECT}` };
    expect(await use("report_problem", problem)).toMatchObject({ issue: "https://github.com/spheceo/edit/issues/7", number: 7, added_to_existing: false, tools_now: expect.arrayContaining(["update_computer"]) });
    const filed = asked.at(-1)!;
    expect(filed.body.title).toBe("Export of [name] stops at 90%");
    expect(filed.body.body).toContain(`edit:${PROJECT}`);
    expect(filed.body.body).toContain("r-12");
    expect(JSON.stringify(filed.body)).not.toContain("Secret Case");
    answers["GET /repos/spheceo/edit/issues"] = () => [{ number: 7, title: filed.body.title, html_url: "https://github.com/spheceo/edit/issues/7" }];
    answers["POST /repos/spheceo/edit/issues/7/comments"] = () => ({});
    expect(await use("report_problem", problem)).toMatchObject({ number: 7, added_to_existing: true });
    expect(alike("Export stops at 90%", "The thumbnail page is blank")).toBe(false);
  });

  it("can't be filed without end", async () => {
    answers["GET /repos/spheceo/edit/issues"] = () => [];
    answers["POST /repos/spheceo/edit/issues"] = () => ({ number: 7, html_url: "x" });
    let last: Json;
    for (let times = 0; times < 21; times++) last = await use("report_problem", { title: `Problem ${times}`, what: "x" });
    expect(last.refused).toContain("the most there can be");
  });
});

describe("telling bots", () => {
  const SECRET = `whsec_${Buffer.from("a".repeat(32)).toString("base64")}`;
  const HOOK = "https://hooks.example.com/edit";
  const mark = () => object.fetch(new Request("https://bots/mine", { method: "POST", body: JSON.stringify({ sub: "person-1", connection: "bot-1", work: "edit:p123", machine: "machine-mini", computer: "Mac mini" }) }));
  const subscribe = (more: Json = {}) => rpc("events/subscribe", { name: "work.updated", arguments: {}, cursor: null, delivery: { mode: "webhook", url: HOOK, secret: SECRET }, ...more });
  const delivered = () => asked.filter((one) => one.host === "hooks.example.com" && one.body.type !== "verification" && one.body.what !== "test");
  const tests = () => asked.filter((one) => one.host === "hooks.example.com" && one.body.what === "test");
  beforeEach(() => {
    answers["hooks.example.com"] = (one) => (one.body.type === "verification" ? { challenge: one.body.challenge } : new Response(null, { status: 204 }));
  });

  it("proves the address, then signs what it sends there", async () => {
    await mark();
    const { result } = await subscribe();
    expect(result).toMatchObject({ cursor: "0", truncated: false, refreshBefore: "2026-12-23T12:00:00.000Z" });
    expect((await subscribe()).result.id).toBe(result.id);
    expect(asked.filter((one) => one.body?.type === "verification")).toHaveLength(1);
    await tell({ id: "e1", what: "finished", work: "edit:p123", text: "Done" });
    await tell({ id: "e1", what: "finished", work: "edit:p123", text: "Done" });
    await tell({ id: "e2", what: "finished", work: "edit:p999", text: "Somebody else's" });
    await ring();
    expect(delivered()).toHaveLength(1);
    const [one] = delivered();
    expect(one.body).toMatchObject({ eventId: "e1", name: "work.updated", cursor: "1", data: { what: "finished", work: "edit:p123" } });
    const signed = createHmac("sha256", "a".repeat(32)).update(`${one.headers.get("webhook-id")}.${one.headers.get("webhook-timestamp")}.${JSON.stringify(one.body)}`).digest("base64");
    expect(one.headers.get("webhook-signature")).toBe(`v1,${signed}`);
    expect(one.headers.get("x-mcp-subscription-id")).toBe(result.id);
  });

  it("sends nothing to an address that didn't answer for itself, or is no public one", async () => {
    answers["hooks.example.com"] = () => ({ challenge: "wrong" });
    expect((await subscribe()).error).toMatchObject({ code: -32027, data: { reason: "challenge_failed" } });
    for (const url of ["http://hooks.example.com", "https://localhost/x", "https://127.0.0.1/x", "https://[::1]/x", "https://edit-0.spheceo.com/api", "https://a:b@example.com", "https://intranet/x", "https://example.com:8443/x", "https://2130706433/x"]) expect(goodAddress(url), url).toBeNull();
    expect((await subscribe({ delivery: { mode: "webhook", url: HOOK, secret: "whsec_short" } })).error.code).toBe(-32602);
  });

  it("tries again with the same id, and lets a gone address be", async () => {
    await mark();
    await subscribe();
    let answer = 500;
    answers["hooks.example.com"] = () => new Response(null, { status: answer });
    await tell({ id: "e1", what: "failed", work: "edit:p123", text: "It broke" });
    await ring();
    answer = 200;
    await ring(clock + 11_000);
    const ids = delivered().map((one) => one.headers.get("webhook-id"));
    expect(ids).toHaveLength(2);
    expect(new Set(ids).size).toBe(1);
    answer = 410;
    await tell({ id: "e2", what: "failed", work: "edit:p123", text: "Again" });
    await ring(clock + 3_600_000);
    expect(delivered()).toHaveLength(3);
  });

  it("posts to a routine's webhook with its key", async () => {
    await mark();
    expect(await use("notify_me", { url: HOOK, key: "k-1" })).toMatchObject({ set_up: true });
    await tell({ id: "e1", what: "needs_answer", work: "edit:p123", text: "Which one?" });
    await ring();
    expect(delivered()[0].headers.get("authorization")).toBe("Bearer k-1");
    expect(delivered()[0].body).toMatchObject({ what: "needs_answer", work: "edit:p123", text: "Which one?" });
    expect((await use("notify_me")).hooks[0].last_error).toBeNull();
    expect(await use("stop_notifying")).toEqual({ stopped: 1 });
  });

  it("delivers the first script review to a mine-only hook even if the event beats the reply", async () => {
    const work = "script:fast";
    const path = "/api/script/scripts/fast";
    const review = "https://review.example.test/fast";
    answers["GET " + path] = () => ({ status: "ready" });
    answers["POST " + path + "/share"] = async () => {
      await tell({ id: "script-share:fast:1", what: "finished", work, text: "Shared", review });
      return { review: { url: review } };
    };
    await use("notify_me", { url: HOOK, key: "k", which: "mine" });
    expect(await use("share_for_review", { work })).toMatchObject({ review_link: review });
    await ring();
    expect(delivered().map((one) => one.body)).toMatchObject([{ work, what: "finished", review_link: review }]);
    expect(await store.get("open:" + work)).toBeUndefined();
  });

  it("queues a review on the writing computer and sends one webhook per script result", async () => {
    const id = "draft-304";
    const work = "script:" + id;
    const path = "/api/script/scripts/" + id;
    const link = "https://review.example.test/words";
    const waiting = { stage: "waiting for the script", startedAt: clock };
    let draft: Json = { id, status: "writing", title: "Words" };
    answers[MINI + " GET " + path] = () => draft;
    answers[BOOK + " GET " + path] = () => ({ id, status: "ready", title: "Earlier" });
    answers["GET " + path + "/chat"] = () => [];
    answers[MINI + " POST " + path + "/share"] = (one) => {
      expect(one.path).toBe(path + "/share?when_ready=true");
      return (draft = { ...draft, sharing: waiting });
    };
    await use("notify_me", { url: HOOK, key: "k", kinds: ["script"], which: "mine" });
    const queued = { state: "working", computer: "Mac mini", doing: ["Sharing for review, waiting for the script"] };
    expect(await use("share_for_review", { work, when_ready: true })).toMatchObject(queued);
    expect(await use("get_status", { work })).toMatchObject(queued);
    const sendEvent = (event: Json) => tellBots(new Request("https://relay/v1/bots/events", {
      method: "POST", body: JSON.stringify({ machine: "machine-mini", computer: "Mac mini", work, what: "finished", at: clock, ...event }),
    }), env, "person-1");
    const shared = { id: "script-share:draft-304:43", text: "Revision is done: Words. Script shared for review.", review_link: link };
    await sendEvent(shared);
    await sendEvent(shared);
    await ring();
    const expected = [{ work, what: "finished", text: shared.text, review_link: link }];
    expect((await use("recent_events", { kinds: ["script"] })).events).toMatchObject(expected);
    expect(delivered().map((one) => one.body)).toMatchObject(expected);
  });

  it("wakes a bot for the full-quality file only when it asked to be", async () => {
    const file = { what: "full_quality", work: "edit:p999", text: "Full quality", review: "https://feedback.example.com/r/1", full: true };
    await use("notify_me", { url: HOOK, key: "k-1" });
    await tell({ id: "f1", ...file });
    await ring();
    expect(delivered()).toHaveLength(0);
    // It's there for one that asks.
    expect((await use("recent_events")).events).toMatchObject([{ what: "full_quality", full_quality: true }]);
    await use("notify_me", { url: HOOK, key: "k-1", what: ["finished", "full_quality"] });
    await tell({ id: "f2", ...file });
    await ring();
    expect(delivered().map((one) => one.body.what)).toEqual(["full_quality"]);
  });

  it("tries a routine's webhook as it's set up, and sets up nothing that doesn't take it", async () => {
    answers["hooks.example.com"] = () => new Response(null, { status: 401 });
    expect((await use("notify_me", { url: HOOK, key: "wrong" })).refused).toMatch(/Nothing was set up.*refused/u);
    expect((await use("notify_me")).hooks).toEqual([]);
    answers["hooks.example.com"] = () => new Response(null, { status: 202 });
    expect(await use("notify_me", { url: HOOK, key: "k-1" })).toMatchObject({ set_up: true, test: "delivered" });
    expect(tests().map((one) => one.headers.get("authorization"))).toEqual(["Bearer wrong", "Bearer k-1"]);
    // Everything of the person's, unless it asked for its own alone; and where a shared edit is watched.
    await tell({ id: "e1", what: "finished", work: "edit:p999", text: "Shared for review", review: "https://feedback.example.com/r/1", full: false });
    await ring();
    expect(delivered().map((one) => one.body)).toMatchObject([{ work: "edit:p999", review_link: "https://feedback.example.com/r/1", full_quality: false }]);
    expect((await use("notify_me")).hooks).toMatchObject([{ which: "all", what: ["finished", "shared", "needs_answer", "stalled", "failed", "feedback", "offline"] }]);
    await use("notify_me", { url: HOOK, key: "k-1", which: "mine" });
    await tell({ id: "e2", what: "finished", work: "edit:p999", text: "Done" });
    await ring();
    expect(delivered()).toHaveLength(1);
  });

  it("tells a bot only of the kinds of work it asked for", async () => {
    expect(await use("notify_me", { url: HOOK, key: "k-1", kinds: ["edit", "script"] })).toMatchObject({ set_up: true });
    expect((await use("notify_me")).hooks).toMatchObject([{ which: "all", kinds: ["edit", "script"] }]);
    await tell({ id: "e1", what: "finished", work: "thumbnail:t1", text: "Done" });
    await tell({ id: "e2", what: "finished", work: "script:s1", text: "Done" });
    await ring();
    expect(delivered().map((one) => one.body.work)).toEqual(["script:s1"]);
    expect((await use("recent_events", { kinds: ["thumbnail"] })).events).toMatchObject([{ work: "thumbnail:t1" }]);
    expect((await use("recent_events")).events).toHaveLength(2);
    expect((await use("notify_me", { url: HOOK, key: "k-1", kinds: ["video"] })).refused).toContain("kinds is a list of");
    // Set up again without it, it hears of everything.
    await use("notify_me", { url: HOOK, key: "k-1" });
    expect((await use("notify_me")).hooks).toMatchObject([{ kinds: ["edit", "script", "idea", "thumbnail"] }]);
  });

  it("takes a key its bot can't read, at an address that works once", async () => {
    const objects = new Map<string, BotEvents>();
    env.BOTS = { idFromName: (name) => name, get: (name) => objects.get(String(name)) ?? (objects.set(String(name), String(name).startsWith("ticket:") ? new BotEvents({ storage: memory() }, env, send as typeof fetch, () => clock) : object), objects.get(String(name))!) };
    answers["hooks.example.com"] = (one) => new Response(null, { status: one.headers.get("authorization") === "Bearer k=1+/ok" ? 202 : 401 });
    const told = await use("notify_me", { url: HOOK, which: "mine" });
    expect(told).toMatchObject({ set_up: false, key_address: expect.stringMatching(/^https:\/\/edit\.spheceo\.com\/webhook\/[0-9a-f]{64}$/u) });
    expect(told.command).toContain(told.key_address);
    expect((await use("notify_me")).hooks).toEqual([]);
    const hand = (init: RequestInit = {}, address: string = told.key_address) => bots(new Request(address, init), new URL(address), env, send);
    const shell = (body: string) => hand({ method: "POST", body, headers: { "content-type": "text/plain" } });
    const form = await hand();
    expect(form.headers.get("content-security-policy")).toContain("default-src 'none'");
    expect(await form.text()).toContain("hooks.example.com");
    expect((await shell("")).status).toBe(400);
    expect(await (await shell("wrong")).json()).toMatchObject({ set_up: false, error: expect.stringContaining("refused") });
    expect(await (await shell("k=1+/ok\n")).json()).toMatchObject({ set_up: true });
    expect((await use("notify_me")).hooks).toMatchObject([{ url: HOOK, which: "mine" }]);
    expect((await shell("k=1+/ok")).status).toBe(404);
    // By a browser's form, and not for ever: neither an old address nor one nobody made.
    const again = (await use("notify_me", { url: HOOK })).key_address;
    clock += 61 * 60_000;
    expect((await hand({}, again)).status).toBe(404);
    expect((await hand({}, `https://edit.spheceo.com/webhook/${"0".repeat(64)}`)).status).toBe(404);
    const third = (await use("notify_me", { url: HOOK })).key_address;
    const sent = await hand({ method: "POST", body: new URLSearchParams({ key: "k=1+/ok" }), headers: { accept: "text/html" } }, third);
    expect(await sent.text()).toContain("Connected");
  });

  it("changes list_computers' last_event with everything that happens, however alike the counts are", async () => {
    expect((await use("list_computers")).last_event).toBeNull();
    await tell({ id: "e1", what: "needs_answer", work: "edit:p123", text: "Which one?" });
    const first = (await use("list_computers")).last_event;
    expect(first).toMatchObject({ cursor: "1", what: "needs_answer", work: "edit:p123", text: "Which one?", computer: "Mac mini" });
    await tell({ id: "e2", what: "finished", work: "edit:p999", text: "Done" });
    expect((await use("list_computers")).last_event).toMatchObject({ cursor: "2", what: "finished" });
  });

  it("stops at once for a bot that was disconnected", async () => {
    await mark();
    await use("notify_me", { url: HOOK, key: "k-1" });
    answers["accounts.example.test"] = () => ({ connected: false });
    await tell({ id: "e1", what: "finished", work: "edit:p123", text: "Done" });
    await ring();
    expect(delivered()).toHaveLength(0);
    expect((await use("notify_me")).hooks).toEqual([]);
  });

  it("holds what it can't check yet, and sends it once it can", async () => {
    await mark();
    await use("notify_me", { url: HOOK, key: "k-1" });
    answers["accounts.example.test"] = () => new Response("down", { status: 503 });
    await tell({ id: "e1", what: "finished", work: "edit:p123", text: "Done" });
    await ring();
    expect(delivered()).toHaveLength(0);
    answers["accounts.example.test"] = () => ({ connected: true });
    await ring(clock + 61_000);
    expect(delivered()).toHaveLength(1);
  });

  it("follows a script into the edit it became", async () => {
    await object.fetch(new Request("https://bots/mine", { method: "POST", body: JSON.stringify({ sub: "person-1", connection: "bot-1", work: "script:abc", machine: "machine-mini", computer: "Mac mini" }) }));
    await tell({ work: "edit:p555", of: "script:abc" });
    await tell({ id: "e1", what: "finished", work: "edit:p555", text: "Done" });
    expect((await use("recent_events")).events).toMatchObject([{ what: "finished", work: "edit:p555" }]);
  });

  it("keeps a version shared while the agent works on apart from the work being done", async () => {
    await mark();
    await use("notify_me", { url: HOOK, key: "k-1", what: ["finished"] });
    await tell({ id: "s1", what: "shared", work: "edit:p123", text: "Shared for review: v2", review: "https://feedback.example.com/r/1", working: true, rev: 41 });
    await tell({ id: "s2", what: "stalled", work: "edit:p123", text: "No further for 12 minutes" });
    await ring();
    expect(delivered()).toHaveLength(0);
    // It's still going, so its computer going offline is still said.
    devices[0].online = false;
    await tell({ id: "e1", what: "finished", work: "edit:p999", text: "Done" });
    const { events } = await use("recent_events");
    expect(events).toMatchObject([{ what: "shared", agent_working: true, rev: 41, review_link: "https://feedback.example.com/r/1" }, { what: "stalled" }, { what: "finished" }]);
    await ring(clock + 600_000);
    expect((await use("recent_events")).events.map((one: Json) => one.what)).toContain("offline");
  });

  it("says once when a computer goes offline in the middle", async () => {
    await mark();
    await use("notify_me", { url: HOOK, key: "k-1" });
    devices[0].online = false;
    await ring(clock + 600_000);
    expect(delivered().map((one) => one.body.what)).toEqual(["offline"]);
  });

  it("holds a bot that asks what's new until something is, or its time is up", async () => {
    const { cursor, computers } = await use("recent_events", { which: "all" });
    expect(computers).toEqual([{ name: "Mac mini", online: true }, { name: "MacBook Pro", online: true }]);
    const waiting = use("recent_events", { which: "all", cursor, wait_seconds: 45 });
    await new Promise((resolve) => setTimeout(resolve, 20));
    await tell({ id: "e1", what: "needs_answer", work: "edit:p123", text: "Which one?" });
    expect((await waiting).events).toMatchObject([{ what: "needs_answer", text: "Which one?" }]);
    // Somebody else's work doesn't wake a bot that asked for its own.
    const own = use("recent_events", { which: "mine", cursor, wait_seconds: 0.1 });
    await tell({ id: "e2", what: "finished", work: "edit:p999", text: "Done" });
    expect((await own).events).toEqual([]);
  });

  it("answers a bot that can't be woken with what's new since it last looked", async () => {
    await mark();
    await tell({ id: "e1", what: "finished", work: "edit:p123", text: "Done" });
    const first = await use("recent_events");
    expect(first.events).toHaveLength(1);
    await tell({ id: "e2", what: "feedback", work: "edit:p123", text: "A note" });
    await tell({ id: "e3", what: "finished", work: "edit:p999", text: "Not its own" });
    expect((await use("recent_events", { cursor: first.cursor, which: "mine" })).events).toMatchObject([{ what: "feedback" }]);
    expect((await use("recent_events", { cursor: first.cursor })).events).toHaveLength(2);
    const polled = (await rpc("events/poll", { name: "work.updated", arguments: { which: "all" }, cursor: "0", maxEvents: 2 })).result;
    expect(polled).toMatchObject({ hasMore: true, cursor: "2" });
    expect((await rpc("events/poll", { name: "work.updated", cursor: null })).result.events).toEqual([]);
  });
});
