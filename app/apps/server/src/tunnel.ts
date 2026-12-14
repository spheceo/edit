// This computer, reachable from anywhere by the person signed in on it (Sphe, Dec 9: on the phone, "simply log into
// the accounts site and instantly be able to access your devices"). Always on, nothing to set: once someone is signed
// in, Edit asks its relay for this computer's tunnel (relay devices.ts: a Cloudflare named tunnel and a spheceo.com
// hostname, one per person and computer, never shared) and runs `cloudflared` with its token, kept in memory only.
//
// The tunnel lands on a door of its own: a second listener on loopback (http/server.ts `listen` with a door), never
// the port the window and the CLI use. Every request through it carries the person's accounts access token, checked
// here against the accounts site's keys (issuer, audience "edit", expiry), and must be the person signed in to this
// Edit: anyone else's, however valid, is refused, as is one with none. Let in, it's answered as any request of the
// window's would be (the whole API, its websocket and MCP), the host and API-token checks being for the loopback port.
//
//   GET  /remote/hello     who and what answers here: {machine, name, build, persistent, person, kind, model}
//                          (`kind`: "laptop" | "desktop" | "server", and `model`, machine.ts `hardware`, for the
//                          phone's icon; either null when unknown, and the relay keeps them for when it's offline)
//   POST /remote/session   a session cookie for this Edit's own pages in a web view (12 h, HttpOnly, Secure), so a
//                          phone can show the editor itself; its requests then need no bearer header
//
// One Edit per computer holds the tunnel of a relay (dev's and prod's are each their own): two servers of one relay on
// one computer would both serve one hostname, and Cloudflare would split the phone's requests between them. A lock in
// the user's home names the holder; the default home's Edit (prod) comes before `~/.edit-dev`'s, which comes before
// any other (a trial server's, a test's), and a lower one lets go of the tunnel once a higher one starts.
//
// `persistent` is host mode (host.ts): the server runs from login, window closed or not, so the phone can tell a
// computer that's off or asleep from one whose Edit was only open while its window was. The relay is told again when
// host mode changes (the window's switch, `edit host on|off`), at the next look.
//
// `cloudflared` itself is fetched once into `<home>/bin` (a pinned release, its SHA-256 checked), else taken from
// PATH. It runs as this server's child, so a quit or an update's restart ends it with the rest (serve.ts
// `endLeftovers`); one left by a crash is ended by its pid file as the next starts.

import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import * as fs from "node:fs";
import * as os from "node:os";

import type { Server } from "bun";
import { createRemoteJWKSet, jwtVerify, type JWTVerifyGetKey } from "jose";

import * as accounts from "./accounts.ts";
import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import { defaultHome, hostOn, reach } from "./host.ts";
import { listen } from "./http/server.ts";
import type { Router } from "./http/router.ts";
import * as jobs from "./jobs.ts";
import * as logRead from "./log_read.ts";
import * as machine from "./machine.ts";
import { join, parent } from "./paths.ts";
import * as relay from "./relay.ts";
import * as remoteActions from "./remote_actions.ts";
import { breather } from "./thread.ts";
import { restartSelf } from "./update.ts";
import { BUILD } from "./version.ts";
import * as windowFocus from "./window_focus.ts";

/** The release fetched, and each platform's file and SHA-256 (github.com/cloudflare/cloudflared, 2026.11.2). */
export const CLOUDFLARED = {
  version: "2026.11.2",
  files: {
    "darwin-arm64": { name: "cloudflared-darwin-arm64.tgz", sha256: "f6d58eeec91ad1ec5fd1f7e4a587303772929b2625be5d24068033851c36ff55" },
    "darwin-x64": { name: "cloudflared-darwin-amd64.tgz", sha256: "6153d9ec629174882a3adbff2f7dc5a24b4f3bdd7ccc38eaa84fba26eb890311" },
    "linux-x64": { name: "cloudflared-linux-amd64", sha256: "56f13335143ec0e22772963290683a84a04114a35ec64cbc794a4d39ff9bb8cf" },
    "linux-arm64": { name: "cloudflared-linux-arm64", sha256: "04a7b7f08bce85d56b26ffe1fdbfbb21a074495a363d16f0783c40e25b5c5281" },
  } as Record<string, { name: string; sha256: string }>,
};

/** How often the tunnel is looked at: still ours, still running, still connected. */
const LOOK_MS = 30_000;
/** The longest a failed start waits before trying again. */
const MOST_BACKOFF_MS = 5 * 60_000;
/** A web view's session (`/remote/session`). */
const SESSION_MS = 12 * 60 * 60_000;
const SESSION_COOKIE = "edit_remote";
/** A token checked is remembered this long (its own expiry still bounds it), so a page's burst checks it once. */
const CHECKED_MS = 60_000;

export type State = "off" | "waiting" | "starting" | "connected" | "reconnecting" | "trouble";

interface Running {
  child: Bun.Subprocess;
  hostname: string;
  metrics: number;
  stopping: boolean;
}

const tunnel = {
  app: null as App | null,
  router: null as Router<App> | null,
  door: null as Server<unknown> | null,
  running: null as Running | null,
  state: "off" as State,
  why: null as string | null,
  hostname: null as string | null,
  failures: 0,
  nextTryAt: 0,
  timer: null as ReturnType<typeof setTimeout> | null,
  looking: false,
  /** Host mode as the relay was last told it. */
  told: null as boolean | null,
};

/** Starts keeping this computer reachable (serve.ts, once listening). Not on a trial server: it takes no team work. */
export function start(app: App, router: Router<App>): void {
  if (process.env.EDIT_TRIALS === "1") return;
  tunnel.app = app;
  tunnel.router = router;
  reach.status = status;
  accounts.onSessionChange((what) => {
    if (what === "renewed") return;
    sessions.clear();
    checked.clear();
    // Another person, or nobody: this tunnel was the last one's.
    stopRunning("the sign-in changed");
    soon(1_000);
  });
  process.on("exit", () => {
    try {
      tunnel.running?.child.kill("SIGTERM");
    } catch {
      // Gone already.
    }
    releaseLock();
  });
  soon(3_000);
}

/** What `edit status` and the window say of it. */
export function status(): { state: State; hostname: string | null; why: string | null } {
  return { state: tunnel.state, hostname: tunnel.hostname, why: tunnel.why };
}

function soon(ms: number): void {
  if (tunnel.timer !== null) clearTimeout(tunnel.timer);
  tunnel.timer = setTimeout(() => void look(), ms);
  tunnel.timer.unref?.();
}

function set(state: State, why: string | null = null): void {
  if (state !== tunnel.state || why !== tunnel.why) {
    const said = `${state}${tunnel.hostname !== null && state === "connected" ? ` as ${tunnel.hostname}` : ""}${why !== null ? `: ${why}` : ""}`;
    if (state === "trouble") diag.warn("tunnel", said);
    else diag.info("tunnel", said);
  }
  tunnel.state = state;
  tunnel.why = why;
}

async function look(): Promise<void> {
  if (tunnel.looking || tunnel.app === null) return;
  tunnel.looking = true;
  let next = LOOK_MS;
  try {
    next = await lookOnce(tunnel.app);
  } catch (error) {
    failed(diag.messageOf(error));
  } finally {
    tunnel.looking = false;
    const backoff = tunnel.nextTryAt - Date.now();
    soon(backoff > 0 ? Math.max(1_000, Math.min(next, backoff)) : next);
  }
}

/** One look: what's to be done now. Answers when to look again. */
async function lookOnce(app: App): Promise<number> {
  if (accounts.creator() === null) {
    stopRunning(null);
    releaseLock();
    set("off");
    return LOOK_MS;
  }
  if (!holdLock(app.store.home)) {
    stopRunning(null);
    set("waiting", "another Edit on this computer holds its tunnel");
    return LOOK_MS;
  }
  const running = tunnel.running;
  if (running !== null && running.child.exitCode === null && running.child.signalCode === null) {
    const ready = await readyConnections(running.metrics);
    if (ready > 0) {
      tunnel.failures = 0;
      set("connected");
      // Host mode turned on or off since the relay was told: told again, so the phone says it right.
      if (hostOn(app.store.home) !== tunnel.told) await ask();
      return LOOK_MS;
    }
    set("reconnecting", "cloudflared has no connection to Cloudflare yet");
    return 5_000;
  }
  if (Date.now() < tunnel.nextTryAt) return LOOK_MS;
  set("starting");
  await launch(app);
  // Its first connection takes a second or two.
  return 3_000;
}

function failed(why: string): void {
  tunnel.failures += 1;
  const wait = Math.min(MOST_BACKOFF_MS, 5_000 * 2 ** Math.min(tunnel.failures - 1, 6));
  tunnel.nextTryAt = Date.now() + wait;
  set("trouble", `${why} (again in ${Math.round(wait / 1000)} s)`);
}

// ---- Asking the relay, and running cloudflared ----------

/** The relay's tunnel for this person and computer, pointed at the door: its hostname and token. */
async function ask(): Promise<{ hostname: string; token: string }> {
  const port = openDoor();
  const app = tunnel.app!;
  const persistent = hostOn(app.store.home);
  const { kind, model } = await machine.hardware();
  const answer = await relay.json<{ hostname?: unknown; token?: unknown }>(
    "POST",
    "/v1/devices/tunnel",
    { machine: machine.id(), name: machine.name(), port, persistent, build: BUILD, ...(kind === null ? {} : { kind }), ...(model === null ? {} : { model }) },
    "reaching this computer from afar",
    30,
  );
  if (typeof answer.hostname !== "string" || typeof answer.token !== "string" || answer.token === "") throw new Error("the relay's answer had no tunnel");
  tunnel.told = persistent;
  return { hostname: answer.hostname, token: answer.token };
}

async function launch(app: App): Promise<void> {
  const program = await cloudflared(app.store.home);
  const { hostname, token } = await ask();
  await endLeftover(app.store.home);
  const metrics = await freePort();
  const child = Bun.spawn([program, "tunnel", "--no-autoupdate", "--metrics", `127.0.0.1:${metrics}`, "--loglevel", "warn", "run"], {
    env: { ...process.env, TUNNEL_TOKEN: token },
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
  const running: Running = { child, hostname, metrics, stopping: false };
  tunnel.running = running;
  tunnel.hostname = hostname;
  writePid(app.store.home, child.pid);
  void said(child);
  void child.exited.then((code) => {
    if (tunnel.running === running) tunnel.running = null;
    if (running.stopping) return;
    failed(`cloudflared ended (${code})`);
    soon(1_000);
  });
}

/** What cloudflared says (warnings and errors only), in the log, the same line at most once a minute. */
async function said(child: Bun.Subprocess): Promise<void> {
  const last = new Map<string, number>();
  const decoder = new TextDecoder();
  let held = "";
  const stream = child.stderr;
  if (!(stream instanceof ReadableStream)) return;
  try {
    for await (const chunk of stream) {
      held += decoder.decode(chunk as Uint8Array, { stream: true });
      const lines = held.split("\n");
      held = lines.pop() ?? "";
      for (const line of lines) {
        const plain = line.replace(/^\S+\s+(?:WRN|ERR|INF|DBG)\s+/u, "").trim();
        if (plain === "") continue;
        const key = plain.replace(/\d+/gu, "#").slice(0, 120);
        if (Date.now() - (last.get(key) ?? 0) < 60_000) continue;
        last.set(key, Date.now());
        diag.warn("tunnel", `cloudflared: ${diag.scrub(plain).slice(0, 400)}`);
      }
    }
  } catch {
    // It ended.
  }
}

function stopRunning(why: string | null): void {
  const running = tunnel.running;
  if (running === null) return;
  running.stopping = true;
  tunnel.running = null;
  tunnel.hostname = null;
  try {
    running.child.kill("SIGTERM");
  } catch {
    // Gone already.
  }
  if (why !== null) diag.info("tunnel", `stopped: ${why}`);
}

/** cloudflared's own word: how many connections to Cloudflare it holds (0 when it doesn't answer). */
async function readyConnections(port: number): Promise<number> {
  try {
    const answer = await fetch(`http://127.0.0.1:${port}/ready`, { signal: AbortSignal.timeout(3_000) });
    const body = (await answer.json()) as { readyConnections?: unknown };
    return typeof body.readyConnections === "number" ? body.readyConnections : 0;
  } catch {
    return 0;
  }
}

async function freePort(): Promise<number> {
  const probe = Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { data() {} } });
  const port = probe.port;
  probe.stop(true);
  return port;
}

const pidFile = (home: string) => join(home, "run", "cloudflared.pid");

function writePid(home: string, pid: number): void {
  try {
    fs.mkdirSync(join(home, "run"), { recursive: true });
    fs.writeFileSync(pidFile(home), String(pid));
  } catch (error) {
    diag.warn("tunnel", `keeping cloudflared's pid: ${diag.messageOf(error)}`);
  }
}

/** A cloudflared a crashed run of this home left: ended, else it would serve the tunnel beside the new one. */
async function endLeftover(home: string): Promise<void> {
  let pid: number;
  try {
    pid = Number(await fs.promises.readFile(pidFile(home), "utf8"));
  } catch {
    return;
  }
  if (!Number.isInteger(pid) || pid <= 1 || pid === tunnel.running?.child.pid) return;
  const ps = Bun.spawn(["/bin/ps", "-o", "command=", "-p", String(pid)], { stdout: "pipe", stderr: "ignore" });
  const command = await new Response(ps.stdout).text();
  await ps.exited;
  if (!command.includes("cloudflared")) return;
  try {
    process.kill(pid, "SIGTERM");
    diag.info("tunnel", `ended the cloudflared (${pid}) an earlier run left`);
  } catch {
    // Gone already.
  }
}

/** The cloudflared to run: the pinned release in `<home>/bin` (fetched the first time), else one on PATH. */
async function cloudflared(home: string): Promise<string> {
  const file = CLOUDFLARED.files[`${process.platform}-${process.arch}`];
  const kept = join(home, "bin", `cloudflared-${CLOUDFLARED.version}`);
  if (file !== undefined) {
    if (fs.existsSync(kept)) return kept;
    try {
      await fetchCloudflared(home, file, kept);
      return kept;
    } catch (error) {
      const onPath = Bun.which("cloudflared");
      if (onPath !== null) {
        diag.warn("tunnel", `fetching cloudflared ${CLOUDFLARED.version}: ${diag.messageOf(error)}; using ${onPath}`);
        return onPath;
      }
      throw new Error(`fetching cloudflared ${CLOUDFLARED.version}: ${diag.messageOf(error)}`);
    }
  }
  const onPath = Bun.which("cloudflared");
  if (onPath !== null) return onPath;
  throw new Error(`no cloudflared for ${process.platform}-${process.arch}`);
}

async function fetchCloudflared(home: string, file: { name: string; sha256: string }, kept: string): Promise<void> {
  const url = `https://github.com/cloudflare/cloudflared/releases/download/${CLOUDFLARED.version}/${file.name}`;
  diag.info("tunnel", `fetching cloudflared ${CLOUDFLARED.version} (${file.name})`);
  const answer = await fetch(url, { signal: AbortSignal.timeout(5 * 60_000) });
  if (!answer.ok) throw new Error(`GitHub answered ${answer.status}`);
  const bytes = new Uint8Array(await answer.arrayBuffer());
  const sum = createHash("sha256").update(bytes).digest("hex");
  if (sum !== file.sha256) throw new Error(`its SHA-256 was ${sum}, not the release's`);
  const dir = join(home, "bin");
  await fs.promises.mkdir(dir, { recursive: true });
  const part = `${kept}.part-${process.pid}`;
  if (file.name.endsWith(".tgz")) {
    const unpack = join(dir, `cloudflared-unpack-${process.pid}`);
    await fs.promises.rm(unpack, { recursive: true, force: true });
    await fs.promises.mkdir(unpack, { recursive: true });
    const archive = join(unpack, file.name);
    await Bun.write(archive, bytes);
    const tar = Bun.spawn(["tar", "-xzf", archive, "-C", unpack], { stdout: "ignore", stderr: "pipe" });
    const failure = await new Response(tar.stderr).text();
    if ((await tar.exited) !== 0) throw new Error(`unpacking it: ${failure.trim()}`);
    await fs.promises.rename(join(unpack, "cloudflared"), part);
    await fs.promises.rm(unpack, { recursive: true, force: true });
  } else {
    await Bun.write(part, bytes);
  }
  await fs.promises.chmod(part, 0o755);
  await fs.promises.rename(part, kept);
}

// ---- One Edit per computer and relay ----------

interface Lock {
  pid: number;
  home: string;
  rank: number;
}

/** Who comes first for a computer's tunnel: the default home's Edit (prod), then `~/.edit-dev`'s, then any other. */
export function rankOf(home: string, defaultOne = defaultHome(), userHome = os.homedir()): number {
  if (home === defaultOne) return 2;
  if (home === join(userHome, ".edit-dev")) return 1;
  return 0;
}

/** The lock's file: one per relay, so dev's and prod's tunnels never wait on each other. */
export function lockFile(relayUrl = relay.url(), userHome = os.homedir()): string {
  return join(userHome, ".edit-tunnels", `${createHash("sha256").update(relayUrl).digest("hex").slice(0, 12)}.json`);
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
}

function readLock(file: string): Lock | null {
  try {
    const value = JSON.parse(fs.readFileSync(file, "utf8")) as Partial<Lock>;
    return typeof value.pid === "number" && typeof value.home === "string" && typeof value.rank === "number" ? (value as Lock) : null;
  } catch {
    return null;
  }
}

/**
 * Whether this Edit holds the computer's tunnel for its relay now: free, or held by an Edit that's gone or comes after
 * this one (it lets go at its next look). Ties keep the one holding it.
 */
export function holdLock(home: string, file = lockFile(), pid = process.pid, isAlive = alive): boolean {
  const mine: Lock = { pid, home, rank: rankOf(home) };
  const held = readLock(file);
  if (held !== null && held.pid === pid) return true;
  if (held !== null && held.pid !== pid && isAlive(held.pid) && held.rank >= mine.rank) return false;
  try {
    fs.mkdirSync(parent(file)!, { recursive: true });
    const part = `${file}.${pid}`;
    fs.writeFileSync(part, JSON.stringify(mine));
    fs.renameSync(part, file);
  } catch (error) {
    diag.warn("tunnel", `the tunnel's lock: ${diag.messageOf(error)}`);
    return false;
  }
  // Two that wrote at once: the one whose write stayed holds it.
  return readLock(file)?.pid === pid;
}

function releaseLock(file = lockFile()): void {
  try {
    if (readLock(file)?.pid === process.pid) fs.rmSync(file, { force: true });
  } catch {
    // Nothing to let go.
  }
}

// ---- The door: who may come in ----------

interface VerifiedCaller {
  sub: string;
  admin: boolean;
  name?: string;
  email?: string;
}

let keys: JWTVerifyGetKey | null = null;
let keysFrom = "";
/** Tokens checked lately: the person they named, until when. */
const checked = new Map<string, VerifiedCaller & { until: number }>();
/** Web views' sessions: the person, until when. */
const sessions = new Map<string, VerifiedCaller & { until: number }>();

function keySet(): JWTVerifyGetKey {
  const issuer = accounts.accountsUrl();
  if (keys === null || keysFrom !== issuer) {
    keys = createRemoteJWKSet(new URL(`${issuer}/.well-known/jwks.json`), { timeoutDuration: 10_000, cooldownDuration: 30_000, cacheMaxAge: 10 * 60_000 });
    keysFrom = issuer;
  }
  return keys;
}

/** The person an accounts access token names, once its signature, issuer, audience and expiry are good; else null. */
async function personOf(token: string, now = Date.now()): Promise<VerifiedCaller | null> {
  const kept = checked.get(token);
  if (kept !== undefined && kept.until > now) return kept;
  try {
    const { payload } = await jwtVerify(token, keySet(), { issuer: accounts.accountsUrl(), audience: "edit", clockTolerance: 60, algorithms: ["RS256"] });
    if (typeof payload.sub !== "string" || payload.sub === "") return null;
    if (checked.size > 256) checked.clear();
    const caller: VerifiedCaller & { until: number } = {
      sub: payload.sub,
      admin: payload.admin === true,
      ...(typeof payload.name === "string" && payload.name !== "" ? { name: payload.name } : {}),
      ...(typeof payload.email === "string" && payload.email !== "" ? { email: payload.email } : {}),
      until: Math.min(now + CHECKED_MS, (payload.exp ?? 0) * 1000 + 60_000),
    };
    checked.set(token, caller);
    return caller;
  } catch {
    return null;
  }
}

function cookieOf(header: string | null, name: string): string | null {
  for (const part of (header ?? "").split(";")) {
    const at = part.indexOf("=");
    if (at > 0 && part.slice(0, at).trim() === name) return part.slice(at + 1).trim();
  }
  return null;
}

const refuse = (status: number, error: string) => Response.json({ error }, { status, headers: { "cache-control": "no-store" } });

/** Who's knocking: the person their bearer token or session cookie names, or null. */
async function knocking(request: Request): Promise<(VerifiedCaller & { by: "token" | "session" }) | null> {
  const bearer = /^Bearer\s+(\S+)$/iu.exec(request.headers.get("authorization") ?? "")?.[1];
  if (bearer !== undefined) {
    const found = await personOf(bearer);
    return found === null ? null : { ...found, by: "token" };
  }
  const session = cookieOf(request.headers.get("cookie"), SESSION_COOKIE);
  if (session !== null) {
    const kept = sessions.get(session);
    if (kept !== undefined && kept.until > Date.now()) return { ...kept, by: "session" };
    sessions.delete(session ?? "");
  }
  return null;
}

const HOLD_GROUPS: Record<string, jobs.Kind[]> = {
  agents: ["turn", "fix", "idea", "thumbnail", "writer"],
  exports: ["export", "archive", "share", "full"],
  imports: ["case", "drive", "footage", "script", "upload"],
};
const ALL_HOLD_KINDS: jobs.Kind[] = ["export", "archive", "drive", "smooth", "watch", "upload", "map", "case", "full", "share", "fix", "turn", "idea", "thumbnail", "playback", "script", "footage", "writer"];

function holdKindsOf(names: readonly string[]): jobs.Kind[] {
  const out = new Set<jobs.Kind>();
  for (const raw of names.flatMap((one) => one.split(",")).map((one) => one.trim().toLowerCase()).filter(Boolean)) {
    if (raw === "all") for (const kind of ALL_HOLD_KINDS) out.add(kind);
    else if (HOLD_GROUPS[raw] !== undefined) for (const kind of HOLD_GROUPS[raw]) out.add(kind);
    else if ((ALL_HOLD_KINDS as string[]).includes(raw)) out.add(raw as jobs.Kind);
    else throw new Error(`"${raw}" isn't work Edit can hold (agents, exports, imports, all, or a job kind)`);
  }
  return [...out];
}

function runShell(command: string, seconds = 60): Promise<{ code: number | null; output: string }> {
  const timeoutMs = Math.max(1, Math.min(600, seconds)) * 1000;
  return new Promise((resolve) => {
    const child = spawn("/bin/sh", ["-c", command], { env: process.env, stdio: ["ignore", "pipe", "pipe"] });
    const chunks: Buffer[] = [];
    let bytes = 0;
    const take = (chunk: Buffer) => {
      if (bytes >= 1_000_000) return;
      const room = 1_000_000 - bytes;
      chunks.push(chunk.length > room ? chunk.subarray(0, room) : chunk);
      bytes += Math.min(chunk.length, room);
    };
    child.stdout.on("data", take);
    child.stderr.on("data", take);
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill("SIGKILL");
    }, timeoutMs);
    child.on("close", (code) => {
      clearTimeout(timer);
      const text = diag.scrub(Buffer.concat(chunks).toString("utf8"));
      resolve({ code, output: timedOut ? `${text}\n[timed out after ${Math.round(timeoutMs / 1000)} s]` : text });
    });
  });
}

async function handleAdmin(app: App, by: string, body: Record<string, unknown>): Promise<Response> {
  const action = typeof body.do === "string" ? body.do : "";
  const tell = (text: string) => app.store.emit({ type: "remote-say", by, text });
  try {
    switch (action) {
      case "unstick": {
        const detail = await remoteActions.unstick(app);
        tell(`Unstuck: ${detail}`);
        return Response.json({ ok: true, detail }, { headers: { "cache-control": "no-store" } });
      }
      case "resume": {
        const target = typeof body.project === "string" ? body.project.trim() : "";
        if (target === "") return refuse(400, "resume needs project (project or script id)");
        const detail = await remoteActions.resume(app, target);
        tell(`Resumed: ${detail}`);
        return Response.json({ ok: true, detail }, { headers: { "cache-control": "no-store" } });
      }
      case "restart": {
        if (Array.isArray(body.hold) && body.hold.length > 0) jobs.hold(app.store.home, holdKindsOf(body.hold.map(String)));
        if (body.now === true) {
          tell("Restarting Edit now.");
          diag.info("tunnel", `admin ${by}: restarting now`);
          setTimeout(() => void restartSelf(), 1_500).unref?.();
          return Response.json({ ok: true, detail: "restarting in 1.5 s" }, { headers: { "cache-control": "no-store" } });
        }
        const detail = remoteActions.restart(app);
        tell("Restarting Edit.");
        return Response.json({ ok: true, detail }, { headers: { "cache-control": "no-store" } });
      }
      case "update": {
        if (Array.isArray(body.hold) && body.hold.length > 0) jobs.hold(app.store.home, holdKindsOf(body.hold.map(String)));
        tell("Installing the latest Edit update.");
        diag.info("tunnel", `admin ${by}: installing update`);
        await app.updater.install();
        return Response.json({ ok: true, detail: "update installed" }, { headers: { "cache-control": "no-store" } });
      }
      case "update-when-idle": {
        const detail = remoteActions.updateWhenIdle(app);
        return Response.json({ ok: true, detail }, { headers: { "cache-control": "no-store" } });
      }
      case "hold": {
        const kinds = holdKindsOf(Array.isArray(body.what) ? body.what.map(String) : []);
        if (kinds.length === 0) return refuse(400, "hold needs what (agents, exports, imports, all, or job kinds)");
        jobs.hold(app.store.home, kinds);
        const detail = `holding ${kinds.join(", ")}`;
        tell(`Held ${kinds.join(", ")}`);
        return Response.json({ ok: true, detail }, { headers: { "cache-control": "no-store" } });
      }
      case "release": {
        await jobs.release(app.store.home);
        tell("Released held work.");
        return Response.json({ ok: true, detail: "released held work" }, { headers: { "cache-control": "no-store" } });
      }
      case "say": {
        const message = typeof body.message === "string" ? body.message.trim() : "";
        if (message === "") return refuse(400, "say needs message");
        tell(message);
        return Response.json({ ok: true, detail: "shown" }, { headers: { "cache-control": "no-store" } });
      }
      case "open": {
        windowFocus.focus();
        return Response.json({ ok: true, detail: "opened" }, { headers: { "cache-control": "no-store" } });
      }
      case "sh": {
        const command = typeof body.command === "string" ? body.command : "";
        if (command.trim() === "") return refuse(400, "sh needs command");
        const seconds = typeof body.seconds === "number" ? body.seconds : 60;
        diag.info("tunnel", `admin ${by}: sh ${command.slice(0, 120)}`);
        const res = await runShell(command, seconds);
        return Response.json({ ok: res.code === 0, code: res.code, output: res.output }, { headers: { "cache-control": "no-store" } });
      }
      default:
        return refuse(400, `unknown admin action "${action}"`);
    }
  } catch (error) {
    return refuse(400, diag.messageOf(error));
  }
}

/** Every request through the tunnel: answered here (a refusal, `/remote/*`), or null to let it in. */
export async function door(request: Request): Promise<Response | null> {
  const owner = accounts.creator()?.sub ?? null;
  if (owner === null) return refuse(503, "Nobody is signed in to Edit on this computer.");
  const who = await knocking(request);
  if (who === null) return refuse(401, "Sign in to Edit to reach this computer.");
  if (who.sub !== owner && !who.admin) return refuse(403, "This computer's Edit is signed in to someone else.");
  const url = new URL(request.url);
  const path = url.pathname;
  if (path === "/remote/hello" && request.method === "GET") {
    const app = tunnel.app;
    const { kind, model } = await machine.hardware();
    return Response.json(
      { machine: machine.id(), name: machine.name(), build: BUILD, persistent: app === null ? false : hostOn(app.store.home), person: accounts.email(), kind, model },
      { headers: { "cache-control": "no-store" } },
    );
  }
  if (path === "/remote/session" && request.method === "POST") {
    if (who.by !== "token") return refuse(401, "A session is made with the access token.");
    const id = randomBytes(32).toString("base64url");
    sessions.set(id, { sub: who.sub, admin: who.admin, name: who.name, email: who.email, until: Date.now() + SESSION_MS });
    for (const [key, one] of sessions) if (one.until <= Date.now()) sessions.delete(key);
    return Response.json(
      { ok: true, expires_in: SESSION_MS / 1000 },
      { headers: { "set-cookie": `${SESSION_COOKIE}=${id}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=${SESSION_MS / 1000}`, "cache-control": "no-store" } },
    );
  }
  if (path === "/remote/diagnostics" && request.method === "GET") {
    if (!who.admin) return refuse(403, "Admins only.");
    const app = tunnel.app;
    if (app === null) return refuse(503, "Edit is starting.");
    const text = diag.scrub(await remoteActions.report(app));
    return new Response(text, { headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" } });
  }
  if (path === "/remote/logs" && request.method === "GET") {
    if (!who.admin) return refuse(403, "Admins only.");
    const app = tunnel.app;
    if (app === null) return refuse(503, "Edit is starting.");
    const since = url.searchParams.get("since");
    const ms = since ? logRead.duration(since) : 2 * 3_600_000;
    const limit = Math.max(1, Math.min(2000, Number(url.searchParams.get("lines") ?? "200") || 200));
    const picked = await logRead.logs(app.store.home, {
      from: Date.now() - (ms ?? 2 * 3_600_000),
      ...(url.searchParams.get("grep") ? { grep: url.searchParams.get("grep")! } : {}),
      ...(url.searchParams.get("level") ? { level: url.searchParams.get("level")! as "warn" | "error" } : {}),
      ...(url.searchParams.get("area") ? { area: url.searchParams.get("area")! } : {}),
      ...(url.searchParams.get("job") ? { job: url.searchParams.get("job")! } : {}),
      limit,
    }, breather());
    return Response.json({ ...picked, lines: picked.lines.map(diag.scrub) }, { headers: { "cache-control": "no-store" } });
  }
  if (path === "/remote/admin" && request.method === "POST") {
    if (!who.admin) return refuse(403, "Admins only.");
    const app = tunnel.app;
    if (app === null) return refuse(503, "Edit is starting.");
    let body: Record<string, unknown>;
    try {
      body = (await request.json()) as Record<string, unknown>;
    } catch {
      return refuse(400, "Send a JSON object.");
    }
    return handleAdmin(app, who.name ?? who.email ?? "Admin", body);
  }
  if (path.startsWith("/remote/")) return refuse(404, "not found");
  return null;
}

/** The door's port: opened the first time it's asked for. */
function openDoor(): number {
  if (tunnel.door === null) {
    tunnel.door = listen(tunnel.app!, tunnel.router!, "127.0.0.1", 0, door) as Server<unknown>;
    diag.info("tunnel", `the door listens on 127.0.0.1:${tunnel.door.port}`);
  }
  return tunnel.door.port ?? 0;
}

/** Tests: the door's sessions and checked tokens forgotten. */
export function resetForTests(): void {
  sessions.clear();
  checked.clear();
  keys = null;
}

/** Tests: a token taken as this person's without asking the accounts site. */
export function trustForTests(token: string, sub: string, admin = false): void {
  checked.set(token, { sub, admin, until: Date.now() + CHECKED_MS });
}
