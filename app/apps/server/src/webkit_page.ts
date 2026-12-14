// An effect's page in WebKit: this Mac's own (scripts/edit-webkit.swift), or WebKitGTK on Linux
// (scripts/edit-webkit-linux.c), each saying why and what it sets right, both speaking the one protocol, as the same
// `Page` the Chrome Edit drives is (chrome_devtools.ts), so looks and renders run it as they ran Chrome: the few
// DevTools commands they send are answered here, and a render's frames are drawn and written by the helper itself
// (`frames`), as `edit capture-frames` does for Chrome, so no frame's PNG crosses the server's thread; on a Mac the
// helper makes them into the chunk's video itself (`encode`), elsewhere it streams them raw to FFmpeg (`stream`).
//
// Used for effects' renders where the helper is found or built (`tools.webkit`); anywhere else, or if it won't start
// (on Linux: no WebKitGTK, or no display), they're drawn in Chrome as before, and a render that fails here is drawn
// again in Chrome (effects.ts). Footage on Linux stays in Chrome (effects.ts `webkitDraws`), and so do the agent's
// looks: WebKit gives a page's errors without their words (a thrown error's stack has no message, and what
// a page with no origin throws as it loads is only "Script error."), which the agent fixes its code by. A play here
// can't keep WebKit's own page processes below it (`playing.keepBelow` reaches the helper, not the processes WebKit
// starts for its pages).

import * as diag from "./diag.ts";
import type { Opening, Page } from "./chrome_devtools.ts";
import * as playing from "./playing.ts";
import * as tools from "./tools.ts";

/** A render's frames: drawn into `dir` as `frame-00042.png`, `landed` told each one's size as it's written, and how long its seek, snapshot and write took. */
export interface FramesSpec {
  indexes: number[];
  fps: number;
  dir: string;
  seekMs: number;
}

/** A render's frames streamed directly as raw premultiplied BGRA into a POSIX FIFO (zero PNGs, zero disk writes). */
export interface StreamSpec {
  indexes: number[];
  fps: number;
  fifo: string;
  seekMs: number;
}

/**
 * A render's chunk made into its H.264 MP4 by the helper itself (a Mac's: edit-webkit.swift `encode`), each frame drawn
 * into the video hardware's own memory: no FIFO, no FFmpeg. `rate` is FFmpeg's (30, or 30000/1001); `bitrate` and `gop`
 * as effects.ts `videoRate` gives them; `stacked`, the colour over its alpha. `restack`: a frame of a plain chunk was
 * see-through, so it stopped there and is to be made again stacked.
 */
export interface EncodeSpec {
  indexes: number[];
  fps: number;
  rate: string;
  out: string;
  stacked: boolean;
  bitrate: number;
  gop: number;
  seekMs: number;
}

export interface WebKitPage extends Page {
  frames(spec: FramesSpec, landed: (index: number, bytes: number, times: FrameTimes, alpha?: boolean) => void): Promise<void>;
  stream?(spec: StreamSpec, landed: (index: number, bytes: number, times: FrameTimes, alpha?: boolean) => void): Promise<void>;
  encode?(spec: EncodeSpec, landed: (index: number, times: FrameTimes) => void): Promise<{ restack: boolean }>;
  probeAlpha?(waitMs?: number): Promise<boolean>;
}

/** A frame's times as the helper tells them (ms): the render's timings (effects.ts `drawnFacts`). An older helper tells none. */
export interface FrameTimes {
  seek_ms?: number;
  shot_ms?: number;
  write_ms?: number;
}

export function isWebKit(page: Page): page is WebKitPage {
  return typeof (page as Partial<WebKitPage>).frames === "function";
}

/** Test hooks: the helper's path in place of the one `tools.webkit` finds (null: none here). */
export const hooks: { helper?: string | null } = {};

/** How long past its own per-seek limit a page drawing a render's frames may go without one before it's given up on. */
export const framesHooks = { quietMs: 30_000 };

let known: Promise<string | null> | null = null;
let knownFor: string | null | undefined;

/** The helper's path once it's known to be there (built first in a dev run), else null. */
export function helper(): Promise<string | null> {
  if (hooks.helper !== undefined) return Promise.resolve(hooks.helper);
  const found = tools.webkit();
  if (found === null) return Promise.resolve(null);
  if (known === null || knownFor !== found.path) {
    knownFor = found.path;
    known = prepare(found.path, found.build).catch(() => null);
  }
  return known;
}

async function prepare(path: string, build: string[] | null): Promise<string | null> {
  if (build !== null) {
    const made = Bun.spawn(build, { stdin: "ignore", stdout: "ignore", stderr: "pipe" });
    const [said, code] = await Promise.all([new Response(made.stderr).text(), made.exited]);
    if (code !== 0) {
      diag.warn("webkit", `edit-webkit didn't build: ${said.trim().split("\n").slice(-1)[0] || `exit ${code}`}`);
      if (!(await Bun.file(path).exists())) return null;
    }
  }
  return (await Bun.file(path).exists()) ? path : null;
}

type Answer = { id?: number; ok?: boolean; error?: string; value?: unknown; data?: string; frame?: number; bytes?: number; alpha?: boolean; restack?: boolean; event?: string } & FrameTimes;

/** The page in a new edit-webkit at `opening`'s size (`card`: its slot of the machine's card, gpu.ts, given back as it ends). */
export async function open(binary: string, opening: Opening, card: { until(done: Promise<unknown>): void } | null = null): Promise<WebKitPage> {
  const command = [binary, String(opening.width), String(opening.height)];
  const child = Bun.spawn(opening.below === true ? playing.belowCommand(command) : command, { stdin: "pipe", stdout: "pipe", stderr: "ignore" });
  card?.until(child.exited);
  const release = opening.below === true ? playing.keepBelow(child.pid) : () => {};
  let gone = false;
  let next = 0;
  const pending = new Map<number, { answer: (message: Answer) => void; fail: (error: Error) => void }>();
  const listeners = new Map<string, Set<(params: Record<string, unknown>) => void>>();
  const end = (why: string) => {
    if (gone) return;
    gone = true;
    release();
    opening.browserLease?.release();
    for (const one of pending.values()) one.fail(new Error(why));
    pending.clear();
  };
  void child.exited.then((code) => end(`${opening.what}: WebKit ended (${code})`));
  void (async () => {
    let rest = "";
    const decoder = new TextDecoder();
    for await (const chunk of child.stdout as ReadableStream<Uint8Array>) {
      rest += decoder.decode(chunk, { stream: true });
      for (let at = rest.indexOf("\n"); at >= 0; at = rest.indexOf("\n")) {
        const line = rest.slice(0, at);
        rest = rest.slice(at + 1);
        let message: Answer;
        try {
          message = JSON.parse(line) as Answer;
        } catch {
          continue;
        }
        if (message.event !== undefined) {
          const named = message.event === "load" ? "Page.loadEventFired" : message.event;
          for (const listener of listeners.get(named) ?? []) listener({});
          continue;
        }
        if (message.id !== undefined) pending.get(message.id)?.answer(message);
      }
    }
  })();

  /** One command, answered by its id (`each`: every answer, for the frames' lines; the last one settles it). */
  const ask = (command: Record<string, unknown>, waitMs: number | null, each?: (message: Answer) => boolean): Promise<Answer> =>
    new Promise((resolve, reject) => {
      if (gone) return reject(new Error(`${opening.what}: WebKit closed`));
      const id = ++next;
      const timer = waitMs === null ? null : setTimeout(() => {
        pending.delete(id);
        reject(new Error(`WebKit ${String(command.op)} timed out`));
      }, waitMs);
      const done = () => {
        if (timer !== null) clearTimeout(timer);
        pending.delete(id);
      };
      pending.set(id, {
        answer: (message) => {
          if (each !== undefined && !each(message)) return;
          done();
          if (message.error !== undefined) reject(new Error(message.error));
          else resolve(message);
        },
        fail: (error) => {
          done();
          reject(error);
        },
      });
      void child.stdin.write(`${JSON.stringify({ id, ...command })}\n`);
      void child.stdin.flush();
    });

  const evaluate = async <T>(expression: string, waitMs = 60_000): Promise<T> => (await ask({ op: "eval", expression }, waitMs)).value as T;

  const call: Page["call"] = async (method, params = {}, waitMs = 60_000) => {
    switch (method) {
      // Always see-through behind, always one pixel a CSS pixel: what these ask is how the helper draws already.
      case "Page.enable":
      case "Emulation.setDefaultBackgroundColorOverride":
        return {};
      case "Emulation.setDeviceMetricsOverride":
        await ask({ op: "resize", width: params.width, height: params.height }, waitMs);
        return {};
      case "Page.navigate":
        // Answered once it's loaded, where Chrome answers as it starts: whoever waits on its load event hears it first.
        await ask({ op: "load", url: params.url }, waitMs);
        return { frameId: "webkit" };
      case "Page.captureScreenshot": {
        const clip = (params.clip ?? {}) as { x?: number; y?: number; width?: number; height?: number; scale?: number };
        const answer = await ask({ op: "shot", x: clip.x ?? 0, y: clip.y ?? 0, width: clip.width ?? opening.width, height: clip.height ?? opening.height, scale: clip.scale ?? 1 }, waitMs);
        return { data: answer.data };
      }
      // WebKit keeps no count of its main thread's work: whoever asks goes by what the page itself says (effects.ts `settle`).
      default:
        throw new Error(`WebKit has no ${method}`);
    }
  };

  const timesOf = (message: Answer): FrameTimes => ({ seek_ms: message.seek_ms, shot_ms: message.shot_ms, write_ms: message.write_ms });
  /** A render's frames drawn by the helper (`command`), `landed` told of each; given up on, the helper closed, once none comes past its seek's limit. */
  const drawn = async (command: Record<string, unknown>, seekMs: number, landed: (message: Answer) => void): Promise<Answer> => {
    const quietMs = seekMs + framesHooks.quietMs;
    let timedOut = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const arm = () => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        timedOut = true;
        page.close();
      }, quietMs);
    };
    arm();
    try {
      return await ask(command, null, (message) => {
        if (message.frame === undefined) return true;
        arm();
        landed(message);
        return false;
      });
    } catch (error) {
      if (timedOut) throw new Error(`${opening.what}: WebKit drew no frame in ${Math.round(quietMs / 1000)} s (timed out)`);
      throw error;
    } finally {
      clearTimeout(timer);
    }
  };

  const page: WebKitPage = {
    call,
    evaluate,
    on(event, listener) {
      let set = listeners.get(event);
      if (set === undefined) listeners.set(event, (set = new Set()));
      set.add(listener);
      return () => set.delete(listener);
    },
    get closed() {
      return gone;
    },
    close() {
      end(`${opening.what}: WebKit closed`);
      try {
        void child.stdin.end();
      } catch {}
      child.kill();
    },
    frames: async (spec, landed) => {
      await drawn({ op: "frames", ...spec }, spec.seekMs, (message) => landed(message.frame!, message.bytes ?? 0, timesOf(message), message.alpha));
    },
    stream: async (spec, landed) => {
      await drawn({ op: "stream", ...spec }, spec.seekMs, (message) => landed(message.frame!, message.bytes ?? 0, timesOf(message), message.alpha));
    },
    encode: async (spec, landed) => {
      const answer = await drawn({ op: "encode", ...spec }, spec.seekMs, (message) => landed(message.frame!, timesOf(message)));
      return { restack: answer.restack === true };
    },
    async probeAlpha(waitMs = 30_000) {
      const answer = await ask({ op: "alpha" }, waitMs);
      return answer.alpha === true;
    },
  };
  // Started: the page answers before anything is asked of it.
  try {
    await evaluate("1", 30_000);
  } catch (error) {
    page.close();
    throw new Error(`${opening.what}: WebKit didn't start (${diag.messageOf(error)})`);
  }
  return page;
}
