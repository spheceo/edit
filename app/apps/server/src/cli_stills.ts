// `edit stills`: frames of the edit as it exports, saved as pictures for approval (#36, Dec 1: a shell loop of MCP
// `render_frame` calls, each base64 decoded, then `cp` into a folder).
//
//   edit stills <project> <time> [<time> …] [--out <dir>]
//
// A time is seconds (14, 12.5), m:ss (0:14, 1:02.5) or h:mm:ss, or a frame (300f). Each is drawn at the edit's own
// size by the agent's `render_frame` (what the export draws there), written as `<project short id>-<m>m<ss>s.png`
// into `--out` (default a fresh folder in the temp directory), and its path printed.

import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { api, checkFlags, flags, resolveProject, wantHelp } from "./cli_client.ts";

const USAGE = "usage: edit stills <project> <time> [<time> …] [--watermark] [--language <es|de|…>] [--out <dir>] [--json]  (times: 14, 0:14, 1:02.5, 300f)";

/** Extracts any `LIVE:` notices returned by `render_frame` when an effect was drawn live (#53). */
export function liveNotices(parts: readonly Part[]): string[] {
  return parts
    .filter((part) => part.type === "text" && typeof part.text === "string")
    .flatMap((part) => part.text!.split("\n").map((line) => line.trim()))
    .filter((line) => line.startsWith("LIVE:"));
}

type Part = { type: string; text?: string; mimeType?: string; data?: string };

/** One of the agent's MCP tools on `project`, through the running Edit's /mcp: its answer's parts, or its error thrown. */
export async function callTool(name: string, args: Record<string, unknown>, project: string | null): Promise<Part[]> {
  const answer = await api<{ result?: { content?: Part[]; isError?: boolean }; error?: { message?: string } }>(
    "POST",
    `/mcp${project === null ? "" : `?project=${encodeURIComponent(project)}`}`,
    { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } },
  );
  if (answer.error !== undefined) throw new Error(answer.error.message ?? `${name} failed`);
  const parts = answer.result?.content ?? [];
  if (answer.result?.isError === true) throw new Error(parts.map((part) => part.text ?? "").join("\n").trim() || `${name} failed`);
  return parts;
}

/** A time as typed: seconds, m:ss, h:mm:ss, or a frame ("300f"). */
export function parseTime(text: string): { time: number } | { frame: number } {
  const given = text.trim();
  const frame = /^(\d+)f$/iu.exec(given);
  if (frame !== null) return { frame: Number(frame[1]) };
  const parts = given.split(":");
  if (parts.length <= 3 && parts.every((part) => /^\d+(?:\.\d+)?$/u.test(part))) {
    const seconds = parts.reduce((sum, part) => sum * 60 + Number(part), 0);
    if (Number.isFinite(seconds)) return { time: seconds };
  }
  throw new Error(`${text} isn't a time: 14, 12.5, 0:14, 1:02.5 or 300f`);
}

/** A file name's part for a time: "0m14s", "1m02.5s", "f300". */
export function timeName(at: { time: number } | { frame: number }): string {
  if ("frame" in at) return `f${at.frame}`;
  const minutes = Math.floor(at.time / 60);
  const seconds = at.time - minutes * 60;
  const whole = Number.isInteger(seconds) ? String(seconds) : seconds.toFixed(2).replace(/0+$/u, "");
  return `${minutes}m${whole.padStart(whole.includes(".") ? 4 : 2, "0")}s`;
}

const EXTENSIONS: Record<string, string> = { "image/png": "png", "image/jpeg": "jpg", "image/webp": "webp" };

/** Stills asked of the running Edit at once. */
const STILLS_AT_ONCE = 3;

/** `edit stills …` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, ["o", "out", "watermark", "language"], USAGE);
  const [project, ...times] = given.rest;
  if (project === undefined || times.length === 0) throw new Error(USAGE);
  const ats = times.map(parseTime);
  const found = await resolveProject(project);
  const { project: live } = await api<{ project: { settings: { width: number; height: number } } }>("GET", `/api/projects/${encodeURIComponent(found.id)}`);
  const longest = Math.max(live.settings.width, live.settings.height);
  const out = given.get("out") ?? given.get("o") ?? fs.mkdtempSync(path.join(os.tmpdir(), `edit-stills-${found.shortId}-`));
  fs.mkdirSync(out, { recursive: true });
  // A few asked at once (#48: 12 one after another took 19 s): the engine draws one at a time, but each one's live
  // graphics, its picture's encoding and its trip here overlap the next one's drawing. Printed in the order given.
  const written: { at: string; path: string; live?: string[] }[] = Array.from({ length: ats.length });
  const still = async (i: number) => {
    const at = ats[i]!;
    const parts = await callTool("render_frame", { project_id: found.id, ...at, max_size: longest, ...(given.has("watermark") ? { watermark: true } : {}), ...(given.get("language") ? { language: given.get("language") } : {}) }, found.id);
    const picture = parts.find((part) => part.type === "image" && part.data !== undefined);
    if (picture === undefined) throw new Error(`${times[i]}: no picture came back${parts[0]?.text ? ` (${parts[0].text})` : ""}`);
    const file = path.join(out, `${found.shortId}-${given.get("language") ? `${given.get("language")}-` : ""}${timeName(at)}.${EXTENSIONS[picture.mimeType ?? ""] ?? "png"}`);
    fs.writeFileSync(file, Buffer.from(picture.data!, "base64"));
    const liveLines = liveNotices(parts);
    written[i] = { at: times[i]!, path: path.resolve(file), ...(liveLines.length > 0 ? { live: liveLines } : {}) };
  };
  let next = 0;
  let shown = 0;
  await Promise.all(
    Array.from({ length: Math.min(STILLS_AT_ONCE, ats.length) }, async () => {
      while (next < ats.length) {
        await still(next++);
        while (!given.json && shown < written.length && written[shown] !== undefined) {
          const item = written[shown++]!;
          console.log(item.path);
          for (const notice of item.live ?? []) console.error(`  ${notice}`);
        }
      }
    }),
  );
  if (given.json) console.log(JSON.stringify({ project: found.id, stills: written }, null, 2));
}
