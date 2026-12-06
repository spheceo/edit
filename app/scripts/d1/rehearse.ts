import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import { accountsPorts } from "../../apps/relay/src/db/ports/accounts";
import { needAccounts } from "./paths";
import { ACCOUNTS_SITES, RELAYS, remoteD1 } from "./remote";
import { backendOf, empty, Operator, precopy, runBack, runSwitch, type BackRun, type SwitchRun } from "./switch";

/**
 * The rehearsal of the switch and the way back (D1_REWRITE.md, "The switch" 6
 * and "The way back"), in the rehearsal environment: edit-relay-rehearsal,
 * accounts-rehearsal and the D1 `edit-rehearsal`, copying from dev's Convex.
 * Two Edit servers from this checkout stand in for two Macs (their own homes,
 * holders and sign-ins); Mac A talks to the relay through a proxy here that
 * can lose an answer. The switch itself is switch.ts's, step for step as prod
 * runs it; this drives the Macs around it and checks what each should see.
 *
 *   infisical run --env=dev --path=/mamagi -- bun scripts/d1/rehearse.ts servers   start the proxy and both Macs
 *   infisical run --env=dev --path=/mamagi -- bun scripts/d1/rehearse.ts run       the rehearsal, start to end
 *   bun scripts/d1/rehearse.ts stop                                               the Macs and the proxy stopped
 *
 * (from the accounts checkout, which has Infisical's project; the script's path absolute). Dev's Convex is the
 * rehearsal's source: back it up before (`npx convex export --include-file-storage`) and restore it after with
 * `npx convex import --replace-all`, as the run's last lines say. Its people are made up (seeded here, never a
 * person's), and the run's checks print as they pass; any that fails stops it, said with what was seen.
 */

const ENV = "rehearsal" as const;
const STATE = join(homedir(), ".edit-mig");
const APP = join(import.meta.dirname, "../..");
const PROXY_PORT = 7739;
type MacName = "a" | "b";
const MACS: Record<MacName, { port: number; home: string; holder: string; relay: string }> = {
  a: { port: 7731, home: join(homedir(), ".edit-mig-a"), holder: "Rehearsal Mac A", relay: `http://127.0.0.1:${PROXY_PORT}` },
  b: { port: 7732, home: join(homedir(), ".edit-mig-b"), holder: "Rehearsal Mac B", relay: RELAYS[ENV] },
};
const PEOPLE = { a: "rehearsal-mac-a@rehearsal.invalid", b: "rehearsal-mac-b@rehearsal.invalid", op: "rehearsal-switch@rehearsal.invalid" } as const;

const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const say = (line: string) => console.log(`${new Date().toISOString().slice(11, 23)} ${line}`);
const checks: { name: string; ok: boolean; seen: string }[] = [];
function check(name: string, ok: boolean, seen: unknown): void {
  const text = typeof seen === "string" ? seen : JSON.stringify(seen);
  checks.push({ name, ok, seen: text });
  say(`${ok ? "PASS" : "FAIL"} ${name}: ${text.slice(0, 400)}`);
  if (!ok) throw new Error(`Check failed: ${name}`);
}

/** Waits for `ready` to give a value, asking every `every` ms, ended by `ms` (then null). */
async function until<T>(what: string, ms: number, ready: () => Promise<T | null | undefined | false>, every = 1000): Promise<T | null> {
  const end = Date.now() + ms;
  for (;;) {
    const got = await ready().catch(() => null);
    if (got !== null && got !== undefined && got !== false) return got;
    if (Date.now() >= end) {
      say(`waited ${Math.round(ms / 1000)} s for ${what}: not yet`);
      return null;
    }
    await sleep(every);
  }
}

// ── The proxy in front of Mac A: every cloud call noted, and an answer lost on demand ───────────────

type Seen = { at: number; path: string; status: number; lost?: boolean };

function proxy(): void {
  const log: Seen[] = [];
  let lose: string | null = null;
  Bun.serve({
    port: PROXY_PORT,
    hostname: "127.0.0.1",
    idleTimeout: 255,
    async fetch(request) {
      const url = new URL(request.url);
      if (url.pathname === "/__log") return Response.json(log.slice(-500));
      if (url.pathname === "/__lose") {
        lose = url.searchParams.get("path");
        return Response.json({ lose });
      }
      if (request.headers.get("upgrade") !== null) return Response.json({ error: "The rehearsal's proxy carries no sockets." }, { status: 503 });
      const body = request.method === "GET" || request.method === "HEAD" ? undefined : await request.arrayBuffer();
      let path = url.pathname;
      if (url.pathname.endsWith("/convex") && body !== undefined) {
        try {
          path = `${url.pathname} ${String((JSON.parse(new TextDecoder().decode(body)) as { path?: string }).path)}`;
        } catch {
          // Not JSON: its route alone.
        }
      }
      const headers = new Headers(request.headers);
      headers.delete("host");
      const upstream = await fetch(new URL(url.pathname + url.search, RELAYS[ENV]), { method: request.method, headers, body, redirect: "manual" });
      const bytes = await upstream.arrayBuffer();
      if (lose !== null && path.endsWith(` ${lose}`)) {
        lose = null;
        log.push({ at: Date.now(), path, status: upstream.status, lost: true });
        // Landed upstream; the answer never reaches Edit (as a dropped connection would).
        return Response.json({ error: "The rehearsal's proxy lost this answer." }, { status: 502 });
      }
      log.push({ at: Date.now(), path, status: upstream.status });
      const out = new Headers(upstream.headers);
      out.delete("content-encoding");
      out.delete("content-length");
      return new Response(bytes, { status: upstream.status, headers: out });
    },
  });
  say(`proxy on ${PROXY_PORT} → ${RELAYS[ENV]}`);
}

const proxyLog = async () => (await (await fetch(`http://127.0.0.1:${PROXY_PORT}/__log`)).json()) as Seen[];

// ── The Macs ─────────────────────────────────────────────────────────────────

function unit(name: string): string {
  return `edit-mig-${name}`;
}

function startServers(): void {
  const bun = process.execPath;
  const run = (name: string, args: string[], env: Record<string, string>, log: string) => {
    spawnSync("systemctl", ["--user", "stop", unit(name)], { encoding: "utf8" });
    spawnSync("systemctl", ["--user", "reset-failed", unit(name)], { encoding: "utf8" });
    const started = spawnSync("systemd-run", ["--user", `--unit=${unit(name)}`, `--working-directory=${APP}`, `--property=StandardOutput=append:${log}`, `--property=StandardError=append:${log}`, ...Object.entries(env).map(([key, value]) => `--setenv=${key}=${value}`), bun, ...args], { encoding: "utf8" });
    if (started.status !== 0) throw new Error(`systemd-run ${name}: ${started.stderr}`);
  };
  mkdirSync(STATE, { recursive: true, mode: 0o700 });
  run("proxy", [join(import.meta.dirname, "rehearse.ts"), "proxy"], { PATH: process.env.PATH ?? "" }, join(STATE, "proxy.log"));
  for (const [name, mac] of Object.entries(MACS)) {
    mkdirSync(join(mac.home, "logs"), { recursive: true });
    run(name, ["apps/server/src/main.ts", "serve", "--port", String(mac.port), "--home", mac.home], {
      PATH: process.env.PATH ?? "",
      HOME: homedir(),
      EDIT_HOME: mac.home,
      EDIT_RELAY_URL: mac.relay,
      EDIT_ACCOUNTS_URL: ACCOUNTS_SITES[ENV],
      EDIT_CLOUD_HOLDER: mac.holder,
      EDIT_NO_BROWSER: "1",
      EDIT_TRIALS: "1",
    }, join(mac.home, "logs", "serve.out"));
  }
}

function stopServers(): void {
  for (const name of ["a", "b", "proxy"]) spawnSync("systemctl", ["--user", "stop", unit(name)], { encoding: "utf8" });
}

async function api<T = Record<string, unknown>>(mac: MacName, method: string, path: string, body?: unknown): Promise<{ status: number; body: T }> {
  // Edit's own per-run token (last_run.ts `.api-token`), as the `edit` CLI sends it (http/host.ts).
  const token = readFileSync(join(MACS[mac].home, ".api-token"), "utf8").trim();
  const response = await fetch(`http://127.0.0.1:${MACS[mac].port}${path}`, { method, headers: { "x-edit-token": token, ...(body === undefined ? {} : { "content-type": "application/json" }) }, body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(120_000) });
  const text = await response.text();
  let parsed: unknown = text;
  try {
    parsed = JSON.parse(text);
  } catch {
    // Not JSON: the text.
  }
  return { status: response.status, body: parsed as T };
}

const healthy = async (mac: MacName) => (await api(mac, "GET", "/api/health").catch(() => ({ status: 0 }))).status === 200;

// ── People and sign-ins ──────────────────────────────────────────────────────

const env = (name: string) => {
  const value = process.env[name];
  if (value === undefined || value === "") throw new Error(`${name} isn't in the environment: run under infisical run --env=dev --path=/mamagi.`);
  return value;
};

/** A Convex mutation over its HTTP API, as anything calling it directly does: its value, or its ConvexError (`data`). */
async function convexMutation(path: string, args: Record<string, unknown>): Promise<unknown> {
  if (!env("CONVEX_URL").includes("determined-heron-867")) throw new Error("The rehearsal's Convex is dev's.");
  const response = await fetch(`${env("CONVEX_URL").replace(/\/+$/, "")}/api/mutation`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ path, args, format: "json" }) });
  const body = (await response.json()) as { status?: string; value?: unknown; errorMessage?: string; errorData?: unknown };
  if (body.status === "success") return body.value;
  throw Object.assign(new Error(body.errorMessage ?? `Convex answered ${response.status}`), { data: body.errorData });
}

const b64url = (bytes: ArrayBuffer | Uint8Array) => Buffer.from(bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes)).toString("base64url");
const sha256 = async (text: string) => b64url(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
const random = (n = 32) => b64url(crypto.getRandomValues(new Uint8Array(n)));

/** The accounts site's proof that it acts for this person (accounts' convex/accounts.ts `vouched`). */
async function proof(personId: string): Promise<string> {
  const exp = String(Date.now() + 4 * 60_000);
  const key = await crypto.subtle.importKey("raw", new TextEncoder().encode(env("ACCOUNTS_ACTOR_KEY")), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return `${exp}.${b64url(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`person.${personId}.${exp}`)))}`;
}

/** The rehearsal's made-up people, seeded once as admins (accounts:seed), by email → id. */
export async function people(): Promise<Record<keyof typeof PEOPLE, string>> {
  const read = () => {
    const out = spawnSync("npx", ["convex", "data", "accountPeople", "--format", "jsonl", "--limit", "200"], { cwd: needAccounts(), encoding: "utf8", env: process.env });
    if (out.status !== 0) throw new Error(`convex data: ${out.stderr.slice(-300)}`);
    return out.stdout.split("\n").filter((line) => line.startsWith("{")).map((line) => JSON.parse(line) as { _id: string; email: string });
  };
  let rows = read();
  if (!Object.values(PEOPLE).every((email) => rows.some((row) => row.email === email))) {
    await convexMutation("accounts:seed", { token: env("ACCOUNTS_SERVICE_TOKEN"), admins: Object.values(PEOPLE) });
    rows = read();
  }
  const ids = Object.fromEntries(Object.entries(PEOPLE).map(([name, email]) => [name, rows.find((row) => row.email === email)?._id])) as Record<keyof typeof PEOPLE, string | undefined>;
  if (Object.values(ids).some((id) => id === undefined)) throw new Error("The rehearsal's people aren't in Convex.");
  return ids as Record<keyof typeof PEOPLE, string>;
}

/**
 * The step a person takes in a browser (Google, then "Continue"): a one-use code issued for this sign-in, by
 * accounts:issueCode on whichever store the accounts site answers from now (Convex, or D1 through the same port the
 * accounts Worker runs), with the site's proof.
 */
async function approve(personId: string, request: { redirectUri: string; challenge: string }, app = "edit"): Promise<string> {
  const code = random(32);
  const args = { personId, proof: await proof(personId), app, codeHash: await sha256(code), redirectUri: request.redirectUri, challenge: request.challenge };
  const onD1 = (await currentState()) !== "convex";
  if (!onD1) {
    const issued = (await convexMutation("accounts:issueCode", { token: env("ACCOUNTS_SERVICE_TOKEN"), ...args })) as { ok: boolean; reason?: string };
    if (!issued.ok) throw new Error(`issueCode refused on Convex: ${issued.reason}`);
  } else {
    const port = new Map(accountsPorts).get("accounts:issueCode");
    if (port === undefined) throw new Error("No D1 port for accounts:issueCode.");
    const ctx = { db: remoteD1(ENV), now: Date.now, random: (n: number) => crypto.getRandomValues(new Uint8Array(n)), origin: ACCOUNTS_SITES[ENV], env: { ACCOUNTS_ACTOR_KEY: env("ACCOUNTS_ACTOR_KEY"), ACCOUNTS_REQUIRE_PROOF: "1" } };
    const issued = (await port.run(ctx as never, args)) as { ok: boolean; reason?: string };
    if (!issued.ok) throw new Error(`issueCode refused on D1: ${issued.reason}`);
  }
  return code;
}

let operator: Operator | null = null;
// Until the run has its operator: the kept sign-in asked, else convex (where every run starts).
let stateOf: () => Promise<string> = async () => (await backendOf(ENV, new Operator(ENV)).catch(() => ({ state: "convex" }))).state;
const currentState = () => stateOf();

/**
 * The switch's own admin sign-in, as prod's is made: switch.ts's device grant against the rehearsal's accounts
 * Worker, kept where switch.ts reads it. The admin's approval at /device (a Google sign-in a script can't do) is
 * accounts:answerDevice with the site's proof, as that page calls it.
 */
async function signInOperator(personId: string): Promise<Operator> {
  const made = new Operator(ENV);
  await made.signIn(async (userCode) => {
    const args = { personId, proof: await proof(personId), userCode: userCode.toUpperCase().replace(/[^A-Z]/g, ""), allow: true };
    const answered = (await convexMutation("accounts:answerDevice", { token: env("ACCOUNTS_SERVICE_TOKEN"), ...args })) as { ok: boolean; reason?: string };
    if (!answered.ok) throw new Error(`answerDevice refused: ${answered.reason}`);
    say(`The operator's device code ${userCode} approved at the rehearsal's accounts site.`);
  });
  return made;
}

/** A Mac signs in as Edit does: its own sign-in started, the code approved, its loopback callback hit with it. */
async function signInMac(mac: MacName, personId: string): Promise<void> {
  const started = await api<{ url: string }>(mac, "POST", "/api/account/sign-in", {});
  const url = new URL(started.body.url);
  const redirectUri = url.searchParams.get("redirect_uri") ?? "";
  const code = await approve(personId, { redirectUri, challenge: url.searchParams.get("code_challenge") ?? "" });
  const back = await fetch(`${redirectUri}?${new URLSearchParams({ code, state: url.searchParams.get("state") ?? "" })}`);
  if (back.status !== 200) throw new Error(`Mac ${mac}'s callback answered ${back.status}`);
  const account = await api<{ signed_in?: boolean; person?: { email?: string } }>(mac, "GET", "/api/account");
  if (account.body.signed_in !== true) throw new Error(`Mac ${mac} isn't signed in after its callback: ${JSON.stringify(account.body)}`);
}

/**
 * A signed-in reviewer's note, as the review site makes it: the reviewer signs in to the feedback app at the
 * rehearsal's accounts Worker (the code grant, as the site's /auth/callback trades it), and the site's Worker calls
 * the relay's `/v1/feedback/call` `note` with its service token and the reviewer's token. The relay checks that token
 * against its own accounts site and, on D1, writes as them (feedback.ts, PortCtx.issuer).
 */
export async function reviewerNote(personId: string, link: string, text: string): Promise<{ id: string | null; status: number; error: string | null }> {
  const verifier = random(48);
  const redirectUri = "http://localhost:8787/auth/callback";
  const code = await approve(personId, { redirectUri, challenge: await sha256(verifier) }, "feedback");
  const signed = await fetch(`${ACCOUNTS_SITES[ENV]}/app/token`, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded", "user-agent": "feedback rehearse.ts" }, body: new URLSearchParams({ client_id: "feedback", grant_type: "authorization_code", code, code_verifier: verifier, redirect_uri: redirectUri }) });
  const tokens = (await signed.json()) as { access_token?: string; error?: string };
  if (!signed.ok || tokens.access_token === undefined) return { id: null, status: signed.status, error: `the reviewer's sign-in: ${tokens.error}` };
  const response = await fetch(`${RELAYS[ENV]}/v1/feedback/call`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-feedback-service": env("CONVEX_SERVICE_TOKEN"), authorization: `Bearer ${tokens.access_token}` },
    body: JSON.stringify({ name: "note", args: { link, text, general: true } }),
  });
  const body = (await response.json().catch(() => ({}))) as { status?: string; value?: { id?: string }; errorMessage?: string; error?: string };
  const id = body.status === "success" && typeof body.value?.id === "string" ? body.value.id : null;
  return { id, status: response.status, error: id === null ? (body.errorMessage ?? body.error ?? JSON.stringify(body)) : null };
}

/** What Mac `mac`'s agent reads of a project's feedback (`pull_feedback` with peek: the review adopted and its notes heard, nothing taken), then the host's list. */
export async function feedbackOn(mac: MacName, projectId: string): Promise<{ peek: string; ids: string[] }> {
  const answer = await api<{ result?: { content?: { text?: string }[] } }>(mac, "POST", `/mcp?project=${encodeURIComponent(projectId)}`, { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "pull_feedback", arguments: { peek: true } } });
  const peek = (answer.body.result?.content ?? []).map((part) => part.text ?? "").join("\n");
  const listed = await api<{ notes?: { id: string }[] }>(mac, "GET", `/api/host/projects/${projectId}/feedback`);
  return { peek, ids: (listed.body.notes ?? []).map((one) => one.id) };
}

const refreshTokenOf = (mac: MacName): string | null => {
  try {
    const values = JSON.parse(readFileSync(join(MACS[mac].home, "sign-in.json"), "utf8")) as Record<string, string>;
    return Object.values(values)[0] ?? null;
  } catch {
    return null;
  }
};

// ── Through the relay, as the switch's admin ─────────────────────────────────

async function relayCall(kind: string, path: string, args: Record<string, unknown>): Promise<{ status: number; body: { status?: string; value?: unknown; errorData?: { code?: string }; errorMessage?: string; error?: string } }> {
  if (operator === null) throw new Error("No operator.");
  const response = await fetch(`${RELAYS[ENV]}/v1/cloud/convex`, { method: "POST", headers: { authorization: `Bearer ${await operator.token()}`, "content-type": "application/json" }, body: JSON.stringify({ kind, path, args }) });
  return { status: response.status, body: (await response.json()) as never };
}

const cloudProject = async (projectId: string) => (await relayCall("query", "edit:getProject", { projectId })).body.value as { rev: number; name: string; lock: { holder: string; until: number } | null } | null;

/** A project's saved state on a Mac (cloud/projects.json): its rev, token and whether it has changes not pushed. */
function savedOn(mac: MacName, projectId: string): { rev?: number; token?: string; dirty?: boolean } {
  try {
    const all = JSON.parse(readFileSync(join(MACS[mac].home, "cloud", "projects.json"), "utf8")) as Record<string, unknown>;
    const projects = (all.projects ?? all) as Record<string, { rev?: number; token?: string; dirty?: boolean }>;
    return projects[projectId] ?? {};
  } catch {
    return {};
  }
}

const status = async (mac: MacName, projectId: string) => (await api<{ rev?: number; sync?: string; dirty?: boolean; lock?: string; holder?: string | null; writable?: boolean; message?: string | null }>(mac, "GET", `/api/projects/${projectId}/cloud`)).body;

async function rename(mac: MacName, projectId: string, name: string): Promise<number> {
  const got = await api<{ rev: number; project: Record<string, unknown> }>(mac, "GET", `/api/projects/${projectId}`);
  if (got.status !== 200) throw new Error(`Mac ${mac} couldn't read ${projectId}: ${got.status}`);
  const put = await api<{ rev?: number; error?: string }>(mac, "PUT", `/api/projects/${projectId}`, { base_rev: got.body.rev, project: { ...got.body.project, name }, origin: "" });
  if (put.status !== 200) throw new Error(`Mac ${mac}'s save of ${projectId} answered ${put.status}: ${JSON.stringify(put.body)}`);
  return put.body.rev ?? 0;
}

/** Mac `mac`'s editor has `projectId` open, as the page says every 30 s: its lock follows. */
function keepOpen(mac: MacName, projectId: string): () => void {
  let on = true;
  void (async () => {
    while (on) {
      await api(mac, "POST", `/api/projects/${projectId}/cloud/open`, { client: "rehearsal", heartbeat: true }).catch(() => {});
      await sleep(20_000);
    }
  })();
  return () => {
    on = false;
  };
}

const lockRow = async (projectId: string) => (await remoteD1(ENV).prepare('SELECT * FROM "editLocks" WHERE "projectId" = ?').bind(projectId).first<{ holder: string; token: string; until: number }>()) ?? null;

/** Something that still calls Convex directly (an old Mac, the old CLI): its write. */
async function oldClientWrite(): Promise<{ landed: boolean; code: string | null; message: string }> {
  try {
    await convexMutation("edit:markSeen", { token: env("CONVEX_SERVICE_TOKEN"), key: "edit:old-client-probe" });
    return { landed: true, code: null, message: "landed" };
  } catch (error) {
    const data = (error as { data?: { code?: string; message?: string } }).data;
    return { landed: false, code: data?.code ?? null, message: data?.message ?? (error instanceof Error ? error.message : String(error)) };
  }
}

// ── The run ──────────────────────────────────────────────────────────────────

async function run(): Promise<void> {
  const started = Date.now();
  for (const mac of ["a", "b"] as const) if (!(await until(`Mac ${mac} to answer`, 120_000, () => healthy(mac), 2000))) throw new Error(`Mac ${mac} isn't running: rehearse.ts servers.`);
  const ids = await people();
  say(`People: ${Object.keys(ids).join(", ")} (made up, seeded in dev's Convex).`);
  operator = await signInOperator(ids.op);
  const op = operator;
  stateOf = async () => (await backendOf(ENV, op)).state;
  const initial = await backendOf(ENV, op);
  if (initial.state !== "convex") throw new Error(`The rehearsal relay is ${initial.state}: it starts on convex.`);
  if ((await remoteD1(ENV).prepare('SELECT count(*) AS n FROM "_changes"').first<{ n: number }>())!.n > 0) await empty(ENV, op);

  for (const mac of ["a", "b"] as const) await signInMac(mac, ids[mac]);
  check("both Macs signed in to the rehearsal's accounts site, sessions on Convex", true, "a, b");

  // A project on Mac A: made, pushed, its lock A's; Mac B opens it read-only.
  const made = await api<{ project: { id: string } }>("a", "POST", "/api/projects", { name: "Rehearsal: the switch", style: "bodycam" });
  const projectId = made.body.project.id;
  const stopA = keepOpen("a", projectId);
  const first = await until("Mac A's first push", 90_000, async () => { const s = await status("a", projectId); return s.sync === "synced" && (s.rev ?? 0) >= 1 && s.lock === "held" ? s : null; });
  check("Mac A made a cloud project, pushed it and holds its lock", first !== null, first);
  const noteBefore = await api<{ id: string }>("a", "POST", `/api/projects/${projectId}/notes`, { text: "Before the pre-copy", frame: 0 });
  check("a note before the pre-copy", noteBefore.status === 200, noteBefore.body);
  const opened = await api("b", "POST", `/api/projects/${projectId}/cloud/open`, { client: "rehearsal" });
  const onB = await until("Mac B to see A holding it", 60_000, async () => { const s = await status("b", projectId); return s.lock === "elsewhere" ? s : null; });
  check("Mac B opened it read-only, held by Mac A", onB !== null && onB.writable === false, { opened: opened.status, onB });

  // The day before: the pre-copy. Then work that only the delta copy carries.
  const precopied = await precopy(ENV, op);
  check("pre-copy of dev's Convex into the rehearsal's D1, Machines and R2, diff empty", true, precopied);
  await rename("a", projectId, "Rehearsal: after the pre-copy");
  const second = await until("Mac A's second push", 90_000, async () => { const s = await status("a", projectId); return s.sync === "synced" && (s.rev ?? 0) >= 2 ? s : null; });
  check("a save after the pre-copy (only the delta carries it)", second !== null, second);
  const noteAfter = await api<{ id: string }>("a", "POST", `/api/projects/${projectId}/notes`, { text: "After the pre-copy", frame: 10 });
  const removed = await api("a", "DELETE", `/api/projects/${projectId}/notes/${noteBefore.body.id}`);
  check("a note added and one deleted after the pre-copy", noteAfter.status === 200 && removed.status === 200, { added: noteAfter.body.id, removed: removed.status });
  const tokenBefore = savedOn("a", projectId).token;
  const revBeforeFence = (await status("a", projectId)).rev ?? 0;

  // The switch, with what the Macs do while it's frozen.
  let duringNote: { status: number; body: unknown } | null = null;
  let oldDuring: Awaited<ReturnType<typeof oldClientWrite>> | null = null;
  let frozenAt = 0;
  const switched: SwitchRun = await runSwitch(ENV, op, {
    frozen: async () => {
      frozenAt = Date.now();
      // A save while frozen: kept on the Mac, backing off.
      await rename("a", projectId, "Rehearsal: saved during the freeze");
      // A one-shot action: told to try again.
      duringNote = await api("a", "POST", `/api/projects/${projectId}/notes`, { text: "During the freeze", frame: 20 });
      oldDuring = await oldClientWrite();
      // Long enough for a renewal (every 30 s) and the save's push to meet the freeze.
      await sleep(8_000);
      const s = await status("a", projectId);
      check("during the freeze, Mac A's save waits on the Mac (dirty, nothing lost)", s.dirty === true, s);
    },
  });
  const thawedAt = switched.thawedAt;
  const note = duringNote as { status: number; body: unknown } | null;
  check("an interactive note during the freeze is told to try again in a minute, and nothing is left", note !== null && note.status >= 400 && /try again in a minute/i.test(JSON.stringify(note.body)), note);
  const old = oldDuring as Awaited<ReturnType<typeof oldClientWrite>> | null;
  check("a write straight to Convex during the freeze is refused (moving), never kept", old !== null && !old.landed && old.code === "moving", old);

  // After the thaw.
  const landed = await until("Mac A's frozen save to land on D1", 150_000, async () => { const s = await status("a", projectId); return s.sync === "synced" && s.dirty === false && (s.rev ?? 0) > revBeforeFence ? s : null; });
  const landedAt = Date.now();
  const onD1 = await cloudProject(projectId);
  check("the save made during the freeze backed off and landed after the thaw, on D1", landed !== null && onD1?.name === "Rehearsal: saved during the freeze" && onD1.rev === landed.rev, { landed, onD1, secondsAfterThaw: (landedAt - thawedAt) / 1000 });
  // Told by their answers, not by this script's clock: the flip answers once settled, so a renewal can be D1's a moment
  // before `thawedAt` is noted (rehearsal 1: renewed at 200 a second before it). The next renewal is at most 30 s away.
  const renewals = async () => (await proxyLog()).filter((one) => one.path.endsWith("edit:renewLock") && one.at >= switched.fencedAt);
  const refused = (await renewals()).filter((one) => one.status === 503);
  const lastRefused = Math.max(0, ...refused.map((one) => one.at));
  const after = (await until("a renewal after the thaw", 60_000, async () => { const ok = (await renewals()).filter((one) => one.status === 200 && one.at > lastRefused); return ok.length > 0 ? ok : null; })) ?? [];
  check("a lock renewal late across the fence was refused while frozen and renewed after the thaw", refused.length > 0 && after.length > 0, { refused: refused.length, renewedAfter: after.length, firstRenewedSecondsAfterThaw: after.length > 0 ? (after[0].at - thawedAt) / 1000 : null });
  const log = await proxyLog();
  const commits = log.filter((one) => one.path.endsWith("edit:commitProject") && one.at >= switched.fencedAt && one.at < thawedAt);
  // A 200 only as the flip settles (the same second as above); never a conflict or a refusal.
  check("Mac A's saves during the freeze were told to wait (503), not refused as conflicts", commits.every((one) => one.status === 503 || (one.status === 200 && one.at >= thawedAt - 10_000)), commits.map((one) => one.status));
  const lock = await lockRow(projectId);
  check("the lock live at the fence is still Mac A's after the thaw, same token, lease extended", lock !== null && lock.holder === MACS.a.holder && lock.token === tokenBefore && lock.until > Date.now(), { holder: lock?.holder, sameToken: lock?.token === tokenBefore, leftS: lock === null ? null : Math.round((lock.until - Date.now()) / 1000), extendedBy: switched.leases });
  const bAfter = await status("b", projectId);
  check("Mac B still sees Mac A holding it", bAfter.lock === "elsewhere", bAfter);
  const oldAfter = await oldClientWrite();
  check("an old client writing straight to Convex after the switch gets a harmless refusal", !oldAfter.landed && oldAfter.code === "moving", oldAfter);

  // A lost commit response: the commit lands on D1, its answer never reaches Mac A.
  await fetch(`http://127.0.0.1:${PROXY_PORT}/__lose?path=edit:commitProject`);
  const revBeforeLost = (await cloudProject(projectId))?.rev ?? 0;
  await rename("a", projectId, "Rehearsal: its answer was lost");
  const lostSeen = await until("the lost answer", 60_000, async () => (await proxyLog()).find((one) => one.lost === true) ?? null);
  const settled = await until("Mac A to settle the lost answer", 150_000, async () => { const s = await status("a", projectId); return s.sync === "synced" && s.dirty === false ? s : null; });
  const afterLost = await cloudProject(projectId);
  // A conflict keeps this Mac's changes aside in projects/kept/<id>/ (cloud_projects.ts `conflict`); history/ is every save's.
  const keptAside = existsSync(join(MACS.a.home, "projects", "kept", projectId)) ? readdirSync(join(MACS.a.home, "projects", "kept", projectId)) : [];
  check("a lost commit answer: the commit landed once, Mac A knew it as its own (nothing kept aside as a conflict), nothing lost", lostSeen !== null && settled !== null && afterLost?.rev === revBeforeLost + 1 && afterLost.name === "Rehearsal: its answer was lost" && settled.rev === afterLost.rev && keptAside.length === 0, { lost: lostSeen, settled, cloud: { rev: afterLost?.rev, name: afterLost?.name }, keptAside });

  // What the way back must keep: a project revision, a note, a review link and its note, and a session, all made on D1.
  await rename("a", projectId, "Rehearsal: the revision the way back keeps");
  const kept = await until("the revision to land", 90_000, async () => { const s = await status("a", projectId); return s.sync === "synced" && s.dirty === false && (s.rev ?? 0) > (afterLost?.rev ?? 0) ? s : null; });
  const postNote = await api<{ id: string }>("a", "POST", `/api/projects/${projectId}/notes`, { text: "Left on D1", frame: 30 });
  check("a note after the switch (on D1)", postNote.status === 200 && typeof postNote.body.id === "string", postNote.body);
  const published = await relayCall("mutation", "reviews:publish", { sourceId: projectId, title: "Rehearsal: the switch", kind: "video", key: `edit/reviews/${projectId}/v1.mp4`, meta: { duration: 1 }, sourceRev: kept?.rev ?? 0 });
  const review = published.body.value as { reviewId: string; token: string; url: string; version: number } | undefined;
  const reviewNote = await reviewerNote(ids.b, review?.token ?? "", "A reviewer's note on D1");
  const reviewNoteId = reviewNote.id;
  check("a review link, and a signed-in reviewer's note on it through the review site's relay route, after the switch (on D1)", review !== undefined && typeof reviewNoteId === "string", { url: review?.url, reviewNoteId, publish: published.status, note: reviewNote.status, error: reviewNote.error });
  const heardOnD1 = await feedbackOn("b", projectId);
  check("Mac B's agent hears the reviewer's note and the project's note (on D1)", heardOnD1.ids.includes(String(reviewNoteId)) && heardOnD1.ids.includes(`app:${postNote.body.id}`), heardOnD1.ids);
  // Mac B signs in again on D1: a session made after the switch.
  await api("b", "POST", "/api/account/sign-out", {});
  await signInMac("b", ids.b);
  const bSession = refreshTokenOf("b");
  const bAccount = await api<{ signed_in?: boolean }>("b", "GET", "/api/account");
  check("Mac B signed in again after the switch: its session is D1's", bAccount.body.signed_in === true && bSession !== null, { signedIn: bAccount.body.signed_in });
  const linkOnB = await api<{ id?: string }>("b", "GET", `/api/host/review-project?link=${encodeURIComponent(review?.url ?? "")}`);
  check("Mac B finds the project by the review link (on D1)", linkOnB.body.id === projectId, linkOnB.body);
  const keptRev = kept?.rev ?? 0;
  stopA();

  // The way back.
  const back: BackRun = await runBack(ENV, op);
  check("the way back: D1's change log into Convex, checked against D1's tables and a fresh export, relay on convex", true, back);

  // The same session, review link, note ids and revision, through an Edit server on Convex.
  stopServers();
  // Mac B forgets the reviews it heard on D1 (its reviews.json), so what it reads back comes from Convex alone.
  rmSync(join(MACS.b.home, "reviews.json"), { force: true });
  startServers();
  for (const mac of ["a", "b"] as const) await until(`Mac ${mac} to answer again`, 120_000, () => healthy(mac), 2000);
  const bBack = await until("Mac B's session renewed from Convex", 60_000, async () => { const a = await api<{ signed_in?: boolean }>("b", "GET", "/api/account"); return a.body.signed_in === true ? a.body : null; });
  check("Mac B's post-switch session renews on Convex after the way back (a new refresh token issued)", bBack !== null && refreshTokenOf("b") !== bSession, { signedIn: bBack?.signed_in, rotated: refreshTokenOf("b") !== bSession });
  const linkBack = await api<{ id?: string }>("b", "GET", `/api/host/review-project?link=${encodeURIComponent(review?.url ?? "")}`);
  check("the post-switch review link finds the project through Mac B, on Convex", linkBack.body.id === projectId, linkBack.body);
  const heardBack = await feedbackOn("b", projectId);
  const ids2 = heardBack.ids;
  check("the post-switch notes (the reviewer's and the project's) by their ids through Mac B, on Convex", ids2.includes(String(reviewNoteId)) && ids2.includes(`app:${postNote.body.id}`), { reviewNoteId, noteId: postNote.body.id, seen: ids2 });
  const projectBack = await until("the project at its post-switch revision on Convex", 60_000, async () => { const card = await cloudProject(projectId); return card !== null && card.rev === keptRev ? card : null; });
  check("the post-switch project revision is Convex's after the way back", projectBack !== null && projectBack.name === "Rehearsal: the revision the way back keeps", projectBack);
  const reopened = await api("b", "POST", `/api/projects/${projectId}/cloud/open`, { client: "rehearsal" });
  const bRev = await until("Mac B's copy at that revision", 60_000, async () => { const s = await status("b", projectId); return s.rev === keptRev ? s : null; });
  check("Mac B reads that revision through its Edit server, on Convex", bRev !== null, { opened: reopened.status, bRev });
  // Mac A's lease lapsed during the way back (its editor closed, minutes frozen): Mac B, opening it first, holds it
  // now (rehearsal 1: Mac A's save then answered 423, as Edit should), so the next revision is Mac B's.
  const stopB = keepOpen("b", projectId);
  await rename("b", projectId, "Rehearsal: saved on Convex after the way back");
  const afterBack = await until("Mac B's save on Convex after the way back", 120_000, async () => { const s = await status("b", projectId); return s.sync === "synced" && s.dirty === false && (s.rev ?? 0) === keptRev + 1 ? s : null; });
  stopB();
  const onConvex = await cloudProject(projectId);
  check("the next revision is saved on Convex after the way back (Mac B, holding it now)", afterBack !== null && onConvex?.rev === keptRev + 1 && onConvex.name === "Rehearsal: saved on Convex after the way back", { afterBack, cloud: { rev: onConvex?.rev, name: onConvex?.name, holder: onConvex?.lock?.holder } });

  const summary = { checks: checks.length, passed: checks.filter((one) => one.ok).length, fenceToThawSeconds: switched.seconds.fenceToThaw, switched: { ...switched, delta: { ...switched.delta, fileIds: switched.delta.fileIds.length } }, back, minutes: (Date.now() - started) / 60_000, frozenHookAt: frozenAt };
  writeFileSync(join(STATE, `rehearsal-${new Date(started).toISOString().replace(/[:.]/g, "-")}.json`), JSON.stringify({ summary, checks }, null, 1));
  say(`Rehearsal done: ${summary.passed}/${summary.checks} checks, fence → thaw ${summary.fenceToThawSeconds.toFixed(1)} s. Now restore dev's Convex from its backup.`);
}

if (import.meta.main) {
  const step = process.argv[2];
  if (step === "proxy") proxy();
  else if (step === "servers") startServers();
  else if (step === "stop") stopServers();
  else if (step === "run") {
    run().catch((error: unknown) => {
      console.error(error instanceof Error ? error.stack ?? error.message : String(error));
      writeFileSync(join(STATE, `rehearsal-failed-${Date.now()}.json`), JSON.stringify({ checks, error: String(error) }, null, 1));
      process.exit(1);
    });
  } else throw new Error("Say servers, run, stop (or proxy, which servers starts).");
}
