// An effect's frames drawn and written by a process of their own (`edit capture-frames`), not on the server's thread.
//
// Each frame of a render is a 1080p PNG Chrome sends as base64 in a DevTools message: about 20 MB of strings and
// buffers made and dropped a frame on the server's one thread, a few frames a second. With four compilations
// rendering (Nov 26, mandalorian) the server swung between 1.6 and 4.1 GB a minute, its collections held the thread
// for seconds at a time (18 min of every hour), and a frame took a second where Chrome draws it in a tenth. Here a
// render's Chrome page gets a second DevTools connection from this process, which seeks, shoots and writes each frame
// it's given and says one short line a frame on stdout: the server only counts them.
//
//   stdin: a Spec as JSON. stdout: one JSON line a frame, `{"index":n,"bytes":b,"seek_ms":…,"shot_ms":…,"write_ms":…}`
//   (how long its seek, screenshot and write took: the render's timings, effects.ts `drawnFacts`), or
//   `{"error":"…"}` and exit 1.
//
// Chrome speaks DevTools over a pipe (fds 3 and 4, `--remote-debugging-pipe`), not a port: Edit listens on one port
// and nothing else (Nov 30). A pipe has one end, so a render's Chrome gets a relay (`edit capture-frames relay
// <socket>`, below): the server talks to Chrome through the relay's stdin and stdout, and each capture connects to
// the relay's Unix socket in the page's profile folder. The relay passes whole messages on, numbering each
// connection's commands apart and sending each answer back to who asked; a frame's 20 MB goes from Chrome to its
// capture without the server seeing it.

import * as fs from "node:fs";
import * as net from "node:net";
import { join } from "node:path";

import { seekExpression } from "./effect_seek.ts";

export interface Spec {
  /** The page's DevTools address: `unix:<the relay's socket>#<the page's target id>` (`pageAddress`). */
  target: string;
  /** The frames to draw, by index, in order. */
  indexes: number[];
  fps: number;
  width: number;
  height: number;
  /** Where each frame is written, as `frame-00042.png`. */
  dir: string;
  /** How long one seek may take before the page's own errors are asked for. */
  seekMs: number;
}

/** A page's address on a relay's socket, for a capture's own connection to it. */
export function pageAddress(socket: string, targetId: string): string {
  return `unix:${socket}#${targetId}`;
}

function parseTarget(target: string): { path: string; targetId: string } {
  const found = /^unix:(.+)#([^#]+)$/.exec(target);
  if (found === null) throw new Error(`Rendering an effect: ${target} isn't a page's address.`);
  return { path: found[1]!, targetId: found[2]! };
}

/**
 * Each whole DevTools message from `stream` (NUL-ended, as Chrome's pipe sends them) to `each`, as it completes.
 * Ends when the stream does.
 */
export async function readFrames(stream: AsyncIterable<Uint8Array>, each: (message: Buffer) => void): Promise<void> {
  let parts: Buffer[] = [];
  for await (const chunk of stream) {
    const bytes = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    let from = 0;
    for (let at = bytes.indexOf(0); at >= 0; at = bytes.indexOf(0, from)) {
      parts.push(bytes.subarray(from, at));
      each(parts.length === 1 ? parts[0]! : Buffer.concat(parts));
      parts = [];
      from = at + 1;
    }
    if (from < bytes.length) parts.push(bytes.subarray(from));
  }
}

export function frameName(index: number): string {
  return `frame-${String(index).padStart(5, "0")}.png`;
}

type Answer = { result?: Record<string, unknown>; error?: { message?: string } };

/** Draws `spec`'s frames, saying each as it lands (`say`); what went wrong is thrown, in the words the render says it. */
export async function capture(spec: Spec, say: (line: Record<string, unknown>) => void): Promise<void> {
  const { path, targetId } = parseTarget(spec.target);
  const socket = net.connect(path);
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Rendering an effect: Chrome's connection timed out.")), 15_000);
    socket.once("connect", () => {
      clearTimeout(timer);
      resolve();
    });
    socket.once("error", () => {
      clearTimeout(timer);
      reject(new Error("Rendering an effect: Chrome's connection failed."));
    });
  });
  let next = 0;
  const pending = new Map<number, (answer: Answer) => void>();
  let gone = false;
  const ended = () => {
    gone = true;
    for (const resolve of pending.values()) resolve({ error: { message: "Chrome went away while it rendered" } });
    pending.clear();
  };
  socket.on("error", ended);
  void readFrames(socket, (raw) => {
    const message = JSON.parse(raw.toString()) as Answer & { id?: number };
    if (message.id === undefined) return;
    pending.get(message.id)?.(message);
    pending.delete(message.id);
  }).finally(ended);
  // Its own session on the page (the relay's other connection is the server's): commands go to it by its id.
  let session: string | null = null;
  const call = (method: string, params: Record<string, unknown>, waitMs: number): Promise<Record<string, unknown>> =>
    new Promise((resolve, reject) => {
      if (gone) return reject(new Error("Chrome went away while it rendered"));
      const id = ++next;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`${method} timed out`));
      }, waitMs);
      pending.set(id, (answer) => {
        clearTimeout(timer);
        if (answer.error !== undefined) reject(new Error(answer.error.message ?? `${method} failed`));
        else resolve(answer.result ?? {});
      });
      socket.write(`${JSON.stringify({ id, method, params, ...(session !== null ? { sessionId: session } : {}) })}\0`);
    });
  const evaluate = async <T>(expression: string, waitMs: number): Promise<T> => {
    const answer = await call("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, waitMs);
    const thrown = answer.exceptionDetails as { text?: string; exception?: { description?: string; value?: unknown } } | undefined;
    if (thrown !== undefined) {
      const value = thrown.exception?.value;
      throw new Error(thrown.exception?.description ?? (value === undefined ? undefined : JSON.stringify(value)) ?? thrown.text ?? "the page threw");
    }
    return (answer.result as { value?: T } | undefined)?.value as T;
  };
  try {
    session = String((await call("Target.attachToTarget", { targetId, flatten: true }, 15_000)).sessionId);
    // A connection's own, as the server's: the page at its size, and nothing behind it, so what it leaves unpainted is
    // see-through (without it here every frame came out opaque, and a see-through effect was never stacked).
    await call("Emulation.setDeviceMetricsOverride", { width: spec.width, height: spec.height, deviceScaleFactor: 1, mobile: false }, 15_000);
    await call("Emulation.setDefaultBackgroundColorOverride", { color: { r: 0, g: 0, b: 0, a: 0 } }, 15_000);
    for (const index of spec.indexes) {
      const time = index / spec.fps;
      const began = performance.now();
      let drawn: { error?: string };
      try {
        drawn = await evaluate<{ error?: string }>(seekExpression(time), spec.seekMs);
      } catch (error) {
        const said = error instanceof Error ? error.message : String(error);
        if (gone || !/timed out/.test(said)) throw error;
        // Its page doesn't answer either: its code running on, or Chrome stuck (the computer's, tried again). One that
        // answers waits on something that never comes: its code's (effects.ts `seekNeverFinished`, #93).
        const errors = await evaluate<string[]>("[...window.__edit.errors]", 5_000).catch(() => null);
        if (errors === null) throw error;
        const head = `its page's seek(${time.toFixed(2)}) never finished in ${spec.seekMs / 1000} s`;
        if (errors.length > 0) throw new Error(`${head}, after it said: ${errors.map(firstLines).join("; ")}`);
        throw new Error(`${head}, though the page answered: it waits on something that never comes (a video that never loads or seeks, a picture or font whose load it awaits and whose error it never hears, a Promise nothing resolves). Give every wait in seek(t) a time limit`);
      }
      if (drawn?.error !== undefined) throw new Error(`its page threw at ${time.toFixed(2)} s: ${firstLines(drawn.error)}`);
      const sought = performance.now();
      const shot = await call("Page.captureScreenshot", { format: "png", optimizeForSpeed: true, clip: { x: 0, y: 0, width: spec.width, height: spec.height, scale: 1 } }, 60_000);
      if (typeof shot.data !== "string") throw new Error(`Chrome drew nothing at ${time.toFixed(2)} s`);
      const shotAt = performance.now();
      // Whole frames only: one cut short by a quit is drawn again.
      const path = join(spec.dir, frameName(index));
      const png = Buffer.from(shot.data, "base64");
      await fs.promises.writeFile(`${path}.partial`, png);
      await fs.promises.rename(`${path}.partial`, path);
      const ms = (from: number, to: number) => Math.round((to - from) * 10) / 10;
      say({ index, bytes: png.length, seek_ms: ms(began, sought), shot_ms: ms(sought, shotAt), write_ms: ms(shotAt, performance.now()) });
    }
  } finally {
    socket.end();
  }
}

/** A page's error as the render says it (effects.ts `firstLines`, kept here so this process loads nothing of the server's). */
function firstLines(error: string): string {
  const lines = error.split("\n").map((line) => line.trim()).filter((line) => line !== "");
  const first = lines[0] ?? "";
  return /^[A-Za-z]*Error:?$/.test(first) && lines[1] !== undefined ? `${first} ${lines[1]}` : first;
}

/** A connection to the relay: its commands' answers come back to it, and every event Chrome sends. */
interface Peer {
  send(message: Buffer): void;
  /** The page sessions it attached: let go when it goes, so a capture killed midway leaves nothing on the page. */
  sessions: Set<string>;
}

/**
 * `edit capture-frames relay <socket>`: one Chrome's pipe (fd 3 to it, fd 4 from it) shared between the server (this
 * process's stdin and stdout) and the captures that connect to `socket`. Ends with the server's side or Chrome's.
 */
export async function relay(socket: string): Promise<void> {
  const toChrome = Bun.file(3).writer();
  const stdout = Bun.stdout.writer();
  let next = 0;
  const routes = new Map<number, { peer: Peer; id: number; attach: boolean }>();
  const peers = new Set<Peer>();
  const send = (message: string) => {
    void toChrome.write(`${message}\0`);
    void toChrome.flush();
  };
  const asked = (peer: Peer, raw: Buffer) => {
    let message: { id?: unknown; method?: unknown };
    try {
      message = JSON.parse(raw.toString()) as typeof message;
    } catch {
      return;
    }
    if (typeof message.id !== "number") return;
    const id = ++next;
    routes.set(id, { peer, id: message.id, attach: message.method === "Target.attachToTarget" });
    send(JSON.stringify({ ...message, id }));
  };
  const gone = (peer: Peer) => {
    peers.delete(peer);
    for (const sessionId of peer.sessions) send(JSON.stringify({ id: ++next, method: "Target.detachFromTarget", params: { sessionId } }));
    for (const [id, route] of routes) if (route.peer === peer) routes.delete(id);
  };
  const server: Peer = {
    send: (message) => {
      void stdout.write(message);
      void stdout.write("\0");
      void stdout.flush();
    },
    sessions: new Set(),
  };
  peers.add(server);
  fs.rmSync(socket, { force: true });
  net
    .createServer((connection) => {
      const peer: Peer = {
        send: (message) => {
          if (connection.writable) connection.write(Buffer.concat([message, Buffer.of(0)]));
        },
        sessions: new Set(),
      };
      peers.add(peer);
      connection.on("error", () => connection.destroy());
      void readFrames(connection, (raw) => asked(peer, raw))
        .catch(() => undefined)
        .finally(() => gone(peer));
    })
    .listen(socket);
  // An answer goes to who asked, by its number (Chrome writes it first, so only the head is read; anything else is
  // read whole); an event goes to everyone (each keeps its own session's).
  const fromChrome = readFrames(Bun.file(4).stream(), (raw) => {
    const head = raw.subarray(0, 32).toString("latin1");
    const found = /^\{"id":(\d+)/.exec(head);
    let id = found === null ? null : Number(found[1]);
    let message: Record<string, unknown> | null = null;
    if (id === null && !head.startsWith('{"method":')) {
      try {
        message = JSON.parse(raw.toString()) as Record<string, unknown>;
      } catch {
        return;
      }
      if (typeof message.id === "number") id = message.id;
    }
    if (id === null) {
      for (const peer of peers) peer.send(raw);
      return;
    }
    const route = routes.get(id);
    routes.delete(id);
    if (route === undefined || !peers.has(route.peer)) return;
    if (route.attach) {
      const sessionId = (JSON.parse(raw.toString()) as { result?: { sessionId?: unknown } }).result?.sessionId;
      if (typeof sessionId === "string") route.peer.sessions.add(sessionId);
    }
    route.peer.send(message !== null ? Buffer.from(JSON.stringify({ ...message, id: route.id })) : Buffer.concat([Buffer.from(`{"id":${route.id}`), raw.subarray(found![0].length)]));
  });
  const fromServer = readFrames(Bun.stdin.stream(), (raw) => asked(server, raw));
  await Promise.race([fromChrome, fromServer]).catch(() => undefined);
  fs.rmSync(socket, { force: true });
  process.exit(0);
}

/** `edit capture-frames`: the Spec on stdin, a line a frame on stdout (`relay <socket>`: a Chrome's relay, above). */
export async function run(): Promise<void> {
  const rest = process.argv.slice(2);
  if (rest[0] === "capture-frames") rest.shift();
  if (rest[0] === "relay" && rest[1] !== undefined) return relay(rest[1]);
  const spec = JSON.parse(await new Response(Bun.stdin.stream()).text()) as Spec;
  try {
    await capture(spec, (line) => process.stdout.write(`${JSON.stringify(line)}\n`));
    process.exit(0);
  } catch (error) {
    process.stdout.write(`${JSON.stringify({ error: error instanceof Error ? error.message : String(error) })}\n`);
    process.exit(1);
  }
}

// Not awaited at the top: a top-level await makes every module that imports this one load asynchronously, and the
// compiled binary then failed to start (nightly-103's smoke test: "Unexpected identifier 'init_cloud_media'").
if (import.meta.main) void run();
