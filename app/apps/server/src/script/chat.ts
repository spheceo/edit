// The conversation with the editor on a footage script: what the producer
// asked and what Claude answered, build and revision alike, kept beside the
// script (`chat.json`) so it survives a reload and goes back to Claude as
// context on the next request, as Repack keeps a script's chat.

import * as fs from "node:fs";

import type { ChatTurn } from "@edit/types/script";

import { writeAtomic } from "../files.ts";
import { join } from "../paths.ts";
import * as live from "./live.ts";

/** What the chat shows for a build's own last read (scripting.ts): Edit's request, not the producer's, though it's on their side (other_projects.ts leaves it out). */
export const FRESH_EYES = "Fresh eyes: the final read.";

/** Turns kept, and how many recent ones go back to Claude. */
const KEPT = 80;
export const SENT = 20;

export function read(dir: string): ChatTurn[] {
  try {
    return JSON.parse(fs.readFileSync(join(dir, "chat.json"), "utf8")) as ChatTurn[];
  } catch {
    return [];
  }
}

function write(dir: string, turns: ChatTurn[]): void {
  writeAtomic(join(dir, "chat.json"), JSON.stringify(turns.slice(-KEPT), null, 2));
}

export function add(dir: string, role: ChatTurn["role"], text: string, costUsd: number | null = null, failed = false, files: string[] = []): void {
  const turns = read(dir);
  turns.push({ role, text: text.trim(), at: Date.now(), ...(costUsd === null ? {} : { costUsd }), ...(failed ? { failed } : {}), ...(files.length > 0 ? { files } : {}), ...(role === "editor" ? worked(failed) : {}) });
  try {
    write(dir, turns);
  } catch {
    // The conversation is a record; a failed write never fails the work.
  }
}

/**
 * The producer's request, said once: a job carried on after a restart
 * (`resumed`) said it already when it was cut off, so it isn't said again
 * when it's still the last thing in the chat (Nov 10: updates go through
 * while Claude writes, and its job starts again after), or only what couldn't
 * be done came after it (footage a message brought that couldn't be added,
 * links.ts, before the revision it hands on to asks). An answer after it
 * settled it: asked again, it's said again. `files`: the footage attached to it.
 */
export function asked(dir: string, text: string, resumed = false, files: string[] = []): void {
  const turns = resumed ? read(dir) : [];
  const at = turns.findLastIndex((turn) => turn.role === "producer");
  if (at >= 0 && turns[at]!.text === text.trim() && turns.slice(at + 1).every((turn) => turn.failed === true)) return;
  add(dir, "producer", text, null, false, files);
}

/** Claude's answer asking to start the script over, waiting for the producer; an earlier ask still waiting is declined. */
export function askReset(dir: string, text: string, costUsd: number | null): void {
  const turns = read(dir).map((turn): ChatTurn => (turn.reset === "pending" ? { ...turn, reset: "declined" } : turn));
  turns.push({ role: "editor", text: text.trim(), at: Date.now(), ...(costUsd === null ? {} : { costUsd }), reset: "pending" });
  write(dir, turns);
}

/** The producer's answer to the waiting ask. */
export function settleReset(dir: string, accepted: boolean): void {
  const turns = read(dir);
  const turn = turns.findLast((one) => one.reset === "pending");
  if (turn === undefined) throw new Error("Claude hasn't asked to start over.");
  turn.reset = accepted ? "accepted" : "declined";
  write(dir, turns);
}

/**
 * An answer's work, from the job's live turn (live.ts): the tools Claude ran
 * and how long it worked, as Repack's chat folds them behind "Worked for 2m".
 * The answer saved is the job's report, not what Claude said on the way, so
 * the tools come before it.
 */
function worked(failed: boolean): Pick<ChatTurn, "trace" | "workedMs" | "partial"> {
  const turn = live.turn();
  if (turn === undefined) return {};
  // One block: what Claude said between them isn't kept, so they read as one run of work.
  const calls = turn.trace.flatMap((group) => group.calls.map((call) => (call.state === "running" ? { ...call, state: failed ? ("error" as const) : ("done" as const) } : call)));
  return { ...(calls.length > 0 ? { trace: [{ at: 0, calls }] } : {}), workedMs: Date.now() - turn.startedAt, ...(failed ? { partial: true } : {}) };
}

/** Starts the conversation again; the script's edits stay. */
export function clear(dir: string): void {
  fs.rmSync(join(dir, "chat.json"), { force: true });
}

/** The recent conversation, as context for Claude. */
export function recent(dir: string): string {
  return read(dir)
    .slice(-SENT)
    .map((turn) => `${turn.role === "producer" ? "Producer" : "Editor"}: ${turn.text}`)
    .join("\n\n");
}
