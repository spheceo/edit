// Footage that didn't come in (Sphe, Nov 18: "an import never stops or asks a
// question because of one file, and missing footage is never silently written
// around"). An import carries on past a recording that fails (imports.ts
// `stillMissing`); each one is tried again by itself as failure.ts says for
// what failed (a dropped line after 1, 5 and 15 minutes, then every 30), and
// joined into the case when it comes (imports.ts `rejoin`: its piece copied
// into the preview, heard, the voices read again). Each script with recordings
// missing has one row in the job table (`missing:<id>`), woken by it and by
// the connection coming back; the table is this computer's own, so the row is
// also what says this Mac ran the import (honest council change 7d, Nov 19:
// the tries lived on a timer in memory, which a restart forgot).
// Writing waits only while a recording is still on its way (`holding`: a
// passing failure in its quick tries, 1, 5 and 15 minutes); one that won't
// come by itself (a file that isn't video, damaged at its source, Edit's own
// refusal) or still not here after them holds nothing: the build starts, the
// writer is told what's missing (`forWriter`), and once it's written what
// comes later is left out with a note, to add from the footage list (JJ's two,
// Nov 22: each waited days on one unreadable file, shown on Home as "Starting
// the workflow" with no way to the note that would have let it go on).

import * as fs from "node:fs";

import type { Choice, MissingRecording, Script } from "@edit/types/writer";

import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import * as failure from "../failure.ts";
import * as durable from "../jobs.ts";
import { join } from "../paths.ts";
import * as jobs from "./jobs.ts";
import * as parts from "./parts.ts";
import * as store from "./store.ts";

/** The script being tried now, and the server's app and data folder (`start`). */
let started: { app: App; data: string } | null = null;
const trying = new Set<string>();

const keyOf = (id: string): string => durable.keyOf("missing", id);

/** When a recording that failed on `error`, tried `tries` times, is tried next (ms since the epoch). */
export function nextAt(tries: number, error: unknown, now = Date.now()): number {
  const kind = failure.kindOf(error);
  return failure.nextTry(kind, Math.max(tries - 1, 0), now, error) ?? now + failure.scaled(failure.PERSON_EVERY_MS.value);
}

/** Script `id` has footage to try again at `at` (the soonest of its recordings): its row waits until then. */
export function schedule(id: string, at: number): void {
  if (started === null) return;
  const home = started.app.store.home;
  const key = keyOf(id);
  const listed = durable.get(home, key);
  if (listed === undefined || !durable.live(listed)) durable.begin(home, "missing", id, {}, "", "trying again by itself");
  // Said as passing, so the connection coming back wakes it at once (jobs.wakePassing).
  durable.settle(home, key, "waiting", { step: "trying again by itself", retry_at: at, args: { waiting_on: "passing" } });
}

/** Starts the tries with the server: each script here with footage missing (its row in the job table) is tried when it's due. */
export function start(app: App, data: string): void {
  started = { app, data };
}

function hasList(dir: string, script: Script): boolean {
  return script.sourceKind === "compilation" ? parts.readVideos(dir) !== null : parts.readManifest(dir) !== null;
}

/** Whether this computer tries script `id`'s footage: its row is here (a teammate's script synced here has none). */
function oursToTry(id: string): boolean {
  if (started === null) return false;
  const listed = durable.get(started.app.store.home, keyOf(id));
  return listed !== undefined && durable.live(listed);
}

/**
 * Tries script `id`'s recordings that are due. Each that comes is joined into
 * the case (a fresh run of its import); each that doesn't is tried again
 * later, its error kept. Nothing runs beside the script's import or Claude.
 */
export async function tryAgain(id: string, all = false): Promise<void> {
  if (started === null || trying.has(id) || !oursToTry(id)) return;
  const { app, data } = started;
  const home = app.store.home;
  const imports = await import("./imports.ts");
  const dir = store.scriptDir(data, id);
  if (imports.importing(id) || jobs.running(id)) {
    schedule(id, Date.now() + failure.scaled(60_000));
    return;
  }
  let script: Script;
  try {
    script = store.read(dir);
  } catch {
    durable.end(home, keyOf(id));
    return;
  }
  const missing = script.missing ?? [];
  if (!hasList(dir, script) || missing.length === 0) {
    durable.end(home, keyOf(id));
    return;
  }
  // Written already: nothing that comes now can be joined (imports.ts `rejoin` refuses), so it isn't fetched every
  // minute for good (Nov 20). Its row ends, and each recording is left out with a note: it's added from the footage list.
  if (written(script)) {
    leaveOut(app, data, id, missing.map((one) => one.id));
    return;
  }
  const now = Date.now();
  const wanted = missing.filter((one) => all || one.nextAt <= now);
  if (wanted.length === 0) {
    schedule(id, Math.min(...missing.map((one) => one.nextAt)));
    return;
  }
  trying.add(id);
  const arrived: string[] = [];
  const tried = new Map<string, MissingRecording>();
  try {
    for (const one of wanted) {
      try {
        await imports.fetchMissing(app, dir, script, one.id);
        arrived.push(one.id);
        diag.info("writer", `${jobs.named(id, script.title)}: ${one.title} came in on try ${one.tries + 2}`);
      } catch (error) {
        // Signed out isn't a try spent on the file: it waits as it was, and signing in wakes it (serve.ts
        // onSessionChange; Fable's last look, Nov 19).
        const tries = failure.kindOf(error) === "signin" ? one.tries : one.tries + 1;
        const at = nextAt(tries + 1, error);
        tried.set(one.id, { ...one, tries, error: diag.scrub(diag.messageOf(error)), nextAt: at, ...(failure.waitsByItself(failure.kindOf(error)) ? {} : { asked: true }) });
        diag.warn("writer", `${jobs.named(id, script.title)}: ${one.title} still didn't come in (try ${tries + 1}, ${failure.kindOf(error)}): ${diag.messageOf(error)}; next try at ${new Date(at).toISOString()}`);
      }
    }
  } finally {
    trying.delete(id);
  }
  // Only the tries are written here (and a recording a case was joined without, `damagedNote`): the rest of the script is as it is now.
  const noted = (script.notes ?? []).filter((note) => note.startsWith(DAMAGED));
  if (tried.size > 0 || noted.length > 0) {
    try {
      script = store.update(dir, (fresh) => {
        if (fresh.missing) fresh.missing = fresh.missing.map((one) => tried.get(one.id) ?? one);
        for (const note of noted) if (!(fresh.notes ??= []).includes(note)) fresh.notes.push(note);
      }, true);
    } catch (error) {
      diag.warn("writer", `${id}: its footage's tries weren't saved: ${diag.messageOf(error)}`);
    }
  }
  if (arrived.length > 0) {
    try {
      imports.rejoin(app, data, id, arrived);
    } catch (error) {
      // Written while it came down: left out, as above, never tried again every minute.
      if (written(script)) {
        leaveOut(app, data, id, (script.missing ?? []).map((one) => one.id));
        return;
      }
      diag.warn("writer", `${jobs.named(id, script.title)}: what came in wasn't joined into the case yet: ${diag.messageOf(error)}`);
      schedule(id, nextAt(1, error));
      return;
    }
  }
  const left = (script.missing ?? []).filter((one) => !arrived.includes(one.id));
  if (left.length > 0) schedule(id, Math.min(...left.map((one) => tried.get(one.id)?.nextAt ?? one.nextAt)));
  else durable.end(home, keyOf(id));
  // A build that waited on it starts once nothing left is still on its way (what came is joined first: its run builds).
  if (arrived.length === 0) imports.buildIfWaiting(app, data, script);
}

/** A passing failure's quick tries (failure.ts: 1, 5 and 15 minutes): writing waits through these, never longer. */
const QUICK_TRIES = (): number => failure.PASSING_WAITS.value.length;

/**
 * The missing recordings writing still waits for: those on their way, a
 * dropped line or a busy encoder or disk in its quick tries. Not one only a
 * person can put right, a refusal the same every time (damaged at its source),
 * or one a long wait away (Drive's day, credit, a sign-in): the writer is told
 * of those and writes the rest.
 */
export function holding(script: Script): MissingRecording[] {
  return (script.missing ?? []).filter((one) => {
    if (one.asked) return false;
    const kind = failure.kindOf(one.error);
    return (kind === "passing" || kind === "encoder" || kind === "room") && one.tries < QUICK_TRIES();
  });
}

/**
 * The note's two answers: Retry now (every missing recording tried at once,
 * in the background), or Write without it (confirmed on the page): left out
 * of the case for now, remembered in its list so it isn't asked again, and a
 * build that waited starts. It can be added to the script later as any
 * footage is.
 */
export async function answer(app: App, data: string, id: string, choice: Choice & { kind: "retry_missing" | "skip_missing" }): Promise<Script> {
  const dir = store.scriptDir(data, id);
  const script = store.read(dir);
  if (choice.kind === "retry_missing") {
    if ((script.missing ?? []).length === 0) return script;
    void tryAgain(id, true);
    return script;
  }
  const imports = await import("./imports.ts");
  if (imports.importing(id) || trying.has(id)) throw new Error("Edit is bringing this footage in right now. Try again in a moment.");
  const one = (script.missing ?? []).find((item) => item.id === choice.id);
  if (one === undefined) return script;
  if (script.sourceKind === "compilation") {
    const videos = parts.readVideos(dir);
    if (videos !== null) parts.writeVideos(dir, { ...videos, missing: (videos.missing ?? []).filter((item) => item !== one.id), skipped: [...new Set([...videos.skipped, one.id])] });
  } else {
    const manifest = parts.readManifest(dir);
    if (manifest !== null) parts.writeManifest(dir, { ...manifest, missing: (manifest.missing ?? []).filter((item) => item !== one.id), skipped: [...new Set([...manifest.skipped, one.id])] });
  }
  const saved = store.update(dir, (fresh) => {
    const left = (fresh.missing ?? []).filter((item) => item.id !== one.id);
    if (left.length > 0) fresh.missing = left;
    else delete fresh.missing;
    fresh.notes ??= [];
    const said = leftOutNote(one.title);
    if (!fresh.notes.includes(said)) fresh.notes.push(said);
  }, true);
  diag.info("writer", `${jobs.named(id, saved.title)}: going on without ${one.title}, as asked`);
  if ((saved.missing ?? []).length === 0) {
    durable.end(app.store.home, keyOf(id));
    // Nothing more to join: the pieces kept for it go.
    fs.rmSync(join(dir, "pieces"), { recursive: true, force: true });
    imports.buildIfWaiting(app, data, saved);
  }
  return saved;
}

/** Whether the script is written (imports.ts `rejoin`'s own test): footage that comes now can't be joined into it. */
function written(script: Script): boolean {
  return script.clips.some((clip) => clip.kind === "cut-in" || (clip.narration ?? "") !== "");
}

/** Recordings that came too late for a written script: off the missing list (in its list's skipped), each with a note, and the row ended. */
function leaveOut(app: App, data: string, id: string, ids: string[]): void {
  const dir = store.scriptDir(data, id);
  try {
    const videos = parts.readVideos(dir);
    if (videos !== null) parts.writeVideos(dir, { ...videos, missing: (videos.missing ?? []).filter((item) => !ids.includes(item)), skipped: [...new Set([...videos.skipped, ...ids])] });
    const manifest = parts.readManifest(dir);
    if (manifest !== null) parts.writeManifest(dir, { ...manifest, missing: (manifest.missing ?? []).filter((item) => !ids.includes(item)), skipped: [...new Set([...manifest.skipped, ...ids])] });
    const saved = store.update(dir, (fresh) => {
      const out = (fresh.missing ?? []).filter((item) => ids.includes(item.id));
      const left = (fresh.missing ?? []).filter((item) => !ids.includes(item.id));
      if (left.length > 0) fresh.missing = left;
      else delete fresh.missing;
      fresh.notes ??= [];
      for (const one of out) {
        const said = tooLateNote(one.title);
        if (!fresh.notes.includes(said)) fresh.notes.push(said);
      }
    }, true);
    diag.info("writer", `${jobs.named(id, saved.title)}: written already, so ${ids.length} recording${ids.length === 1 ? "" : "s"} that didn't come in ${ids.length === 1 ? "is" : "are"} left out (to add from the footage list)`);
  } catch (error) {
    diag.warn("writer", `${id}: leaving out what came too late: ${diag.messageOf(error)}`);
  }
  durable.end(app.store.home, keyOf(id));
}

const tooLateNote = (title: string): string => `${title} didn't come in before the script was written: add it from the footage list.`;

const LEFT_OUT = "Left out at the producer's word: ";
const leftOutNote = (title: string): string => `${LEFT_OUT}${title} didn't come in.`;

const DAMAGED = "Damaged at its source: ";
/** A case joined without one of its recordings, which came down whole but can't be played (imports.ts `fetchVideo`). */
export const damagedNote = (name: string, caseTitle: string): string => `${DAMAGED}${name} (in ${caseTitle}) can't be played, so the case was joined without it.`;

/**
 * What the writer is told of footage not in the case: what's still missing,
 * and what the producer went on without, so it never writes around a gap
 * without saying so. Empty when the case is whole.
 */
export function forWriter(script: Script): string {
  const missing = (script.missing ?? []).map((one) => one.title);
  const leftOut = (script.notes ?? []).filter((note) => note.startsWith(LEFT_OUT)).map((note) => note.slice(LEFT_OUT.length).replace(/ didn't come in\.$/u, ""));
  const damaged = (script.notes ?? []).filter((note) => note.startsWith(DAMAGED)).map((note) => note.slice(DAMAGED.length).replace(/ can't be played, so the case was joined without it\.$/u, ""));
  if (missing.length === 0 && leftOut.length === 0 && damaged.length === 0) return "";
  const lines: string[] = [];
  if (missing.length > 0) lines.push(`Not in the footage yet: ${missing.join(", ")} didn't come in, and Edit is still trying to bring ${missing.length === 1 ? "it" : "them"} in.`);
  if (leftOut.length > 0) lines.push(`Not in the footage: the producer went on without ${leftOut.join(", ")}, which didn't come in.`);
  if (damaged.length > 0) lines.push(`Not in the footage: ${damaged.join(", ")} came down damaged and can't be played.`);
  lines.push("Don't write around the gap as if the case were whole: where the story needs what's missing, say so in your answer.");
  return lines.join(" ");
}

/** Missing footage said in a line, for a refusal: "1 recording didn't come in: CH03.avi". */
export function line(script: Script): string {
  const missing = script.missing ?? [];
  const what = script.sourceKind === "compilation" ? (missing.length === 1 ? "video" : "videos") : missing.length === 1 ? "recording" : "recordings";
  return `${missing.length} ${what} didn't come in: ${missing.map((one) => one.title).join(", ")}`;
}

/** Stops the tries (tests). */
export function stop(): void {
  started = null;
}
