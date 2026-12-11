// `edit cache [clean]` (#37): what the cache holds by area and by project, each project's state and what keeps its
// copies here, through this machine's running server (cache_cleanup.ts has the rules):
//
//   edit cache                          the cache by area and by project, with why each project's copies are here
//   edit cache clean                    the cleaner's pass now, copies no project here uses let go too; what stayed, and why, when the disk is still short
//   edit cache clean --project <id>     that project's copies let go now (never while it's open or working)
//   edit cache clean --older-than 7d    projects not opened here in 7 days let go as done ones, then the pass
//
// Kenobi, Dec 1: `edit cache clean` said "Cleaned 0 files: 0 B freed" with 48 GB cached at 98% disk, and nothing said
// why; the person deleted 2 GB of originals by hand.

import { ago, api, checkFlags, flags, resolveProject, size, table, target, wantHelp, width } from "./cli_client.ts";
import { join } from "./paths.ts";
import { shortId } from "./short_id.ts";

interface Held {
  id: string;
  name: string | null;
  bytes: number;
  copies: number;
  state: string;
  last: number;
  opened: number;
  why: string;
}

interface View {
  dir: string;
  free: number;
  keepFree: number;
  bytes: number;
  areas: { area: string; bytes: number }[];
  projects: Held[];
}

/** Files of a let-go project that stayed for one reason (cache_cleanup.ts `HeldFiles`). */
interface HeldFiles {
  why: string;
  files: number;
  bytes: number;
  examples: string[];
}

/** What a clean did, as the server answers it. */
interface Cleaned {
  files: number;
  bytes: number;
  kept: string | null;
  held?: HeldFiles[];
  view: View;
}

export const USAGE = "use edit cache, or edit cache clean [--project <id>] [--older-than 7d] [--need 20GB]";

/** `7d`, `36h`, `90m` (a bare number is days) as milliseconds; null when it isn't one. */
export function duration(text: string): number | null {
  const match = /^(\d+(?:\.\d+)?)\s*(d|h|m)?$/iu.exec(text.trim());
  if (match === null) return null;
  const value = Number(match[1]);
  const unit = (match[2] ?? "d").toLowerCase();
  const ms = value * (unit === "d" ? 86_400_000 : unit === "h" ? 3_600_000 : 60_000);
  return ms > 0 ? ms : null;
}

/** `20GB`, `500MB`, `1.5TB` (a bare number is GB) as bytes; null when it isn't one. */
export function byteSize(text: string): number | null {
  const match = /^(\d+(?:\.\d+)?)\s*(b|kb|mb|gb|tb)?$/iu.exec(text.trim());
  if (match === null) return null;
  const value = Number(match[1]);
  const unit = (match[2] ?? "gb").toLowerCase();
  const scale = unit === "tb" ? 1e12 : unit === "gb" ? 1e9 : unit === "mb" ? 1e6 : unit === "kb" ? 1e3 : 1;
  return value > 0 ? value * scale : null;
}

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  const [what] = given.rest;
  const out = (value: unknown, text: string) => console.log(given.json ? JSON.stringify(value, null, 2) : text);
  if (what === undefined) {
    checkFlags(given, [], USAGE);
    // A read never starts Edit (cli.ts `startsServer`): with none running, said so, rather than counted without it.
    const view = await api<View>("GET", "/api/host/cache").catch((error: unknown) => {
      if (error instanceof Error && /isn't running/u.test(error.message)) return null;
      throw error;
    });
    if (view === null) {
      out({ dir: join(target.home, "cache"), running: false }, `Edit isn't running here: edit start, then edit cache shows what the cache (${join(target.home, "cache")}) holds and why`);
      return;
    }
    out(view, viewText(view));
    return;
  }
  if (what !== "clean" || given.rest.length > 1) throw new Error(USAGE);
  checkFlags(given, ["project", "older-than", "need"], USAGE);
  const query = given.get("project");
  const older = given.get("older-than");
  const olderThanMs = older === undefined ? undefined : duration(older);
  if (olderThanMs === null) throw new Error(`--older-than takes a time like 7d, 36h or 90m, not "${older}"`);
  const needText = given.get("need");
  const needBytes = needText === undefined ? undefined : byteSize(needText);
  if (needBytes === null) throw new Error(`--need takes a size like 20GB, 500MB or 1.5TB, not "${needText}"`);
  const project = query === undefined ? undefined : await resolveProject(query);
  const done = await api<Cleaned>("POST", "/api/host/cache/clean", {
    ...(project === undefined ? {} : { project: project.id }),
    ...(olderThanMs === undefined ? {} : { older_than_ms: olderThanMs }),
    ...(needBytes === undefined ? {} : { need_bytes: needBytes }),
  });
  out(done, cleanText(done, project?.name ?? null));
}

function head(view: View): string {
  return `The cache holds ${size(view.bytes)} (${view.dir}) · ${size(view.free)} free on its disk, Edit keeps ${size(view.keepFree)} free`;
}

export function viewText(view: View, now = Date.now(), room = width()): string {
  const areas = table(
    view.areas.filter((one) => one.bytes >= 1_000_000).map((one) => ({ area: one.area, size: size(one.bytes) })),
    ["area", "size"],
  );
  const projects = table(
    view.projects
      .filter((one) => one.bytes >= 1_000_000)
      .map((one) => ({
        project: one.id === "" ? "(none)" : shortId(one.id),
        name: one.id === "" ? "no project here uses these" : (one.name ?? ""),
        size: size(one.bytes),
        copies: size(one.copies),
        state: one.state,
        opened: one.opened > 0 ? ago(one.opened, now) : "",
        why: one.why,
      })),
    ["project", "name", "size", "copies", "state", "opened", "why"],
    ["why", "name"],
    room,
    ["copies", "opened", "state"],
  );
  return `${head(view)}\n\n${areas}\n\n${projects}\n\nedit cache clean frees what's safe now · --project <id> lets one go · --older-than 7d lets go what wasn't opened here in 7 days`;
}

/** What stayed, by what keeps it, when the disk is still short of what Edit keeps free (or nothing went): the reason a clean freed little. */
export function keptText(view: View): string[] {
  const byWhy = new Map<string, { bytes: number; projects: number }>();
  for (const one of view.projects) {
    if (one.copies < 1_000_000) continue;
    const kept = byWhy.get(one.why) ?? { bytes: 0, projects: 0 };
    kept.bytes += one.copies;
    kept.projects += one.id === "" ? 0 : 1;
    byWhy.set(one.why, kept);
  }
  return [...byWhy]
    .sort((a, b) => b[1].bytes - a[1].bytes)
    .map(([why, kept]) => `  ${size(kept.bytes).padEnd(8)} ${why}${kept.projects > 0 ? ` (${kept.projects} project${kept.projects === 1 ? "" : "s"})` : ""}`);
}

/**
 * What of the projects let go stayed, by why, each with a file or two to look at (#71): what an agent acts on (a
 * backfill for originals R2 lacks, the export to finish) instead of one line naming every reason there might be.
 */
export function heldText(held: HeldFiles[]): string[] {
  if (held.length === 0) return [];
  const lines = ["What of the projects let go stays, and why:"];
  for (const one of held) {
    lines.push(`  ${String(one.files).padStart(4)} file${one.files === 1 ? " " : "s"} ${size(one.bytes).padEnd(8)} ${one.why}`);
    for (const path of one.examples) lines.push(`         ${path}`);
  }
  return lines;
}

/** What `edit status` is told of the cache (host.ts `cacheNow`). */
export interface CacheNow {
  bytes: number;
  free: number;
  keep_free: number;
  areas: { area: string; bytes: number }[];
}

/**
 * `edit status`'s line on what Edit holds here and the room left (#95: a cache grew to 200 GB in a day and a half,
 * free space 447 → 186 GB, and nothing said so), said as a warning once Edit holds more than its disk has free,
 * or the disk is short of what Edit keeps free: then where to look, and what frees it.
 */
export function cacheStatusLine(cache: CacheNow): string {
  const areas = cache.areas.filter((one) => one.bytes >= 1e9).map((one) => `${one.area} ${size(one.bytes)}`);
  const held = `Edit holds ${size(cache.bytes)} here${areas.length > 0 ? ` (${areas.join(", ")})` : ""} · ${size(cache.free)} free on its disk`;
  if (cache.free < cache.keep_free) return `CACHE: ${held}, short of the ${size(cache.keep_free)} Edit keeps free: edit cache says what each project keeps and why; edit cache clean frees what's safe now`;
  if (cache.bytes > cache.free) return `CACHE: ${held}; Edit holds more than that: edit cache says what each project keeps and why; edit cache clean frees what's safe now`;
  return held;
}

export function cleanText(done: Cleaned, project: string | null): string {
  // Bytes can be freed with no whole file gone (a file cut to its used stretches, a folder's leftovers): said as
  // what was freed, never "0 files: 65 MB freed" (#177).
  const count = done.files === 0 ? (done.bytes === 0 ? " nothing" : "") : ` ${done.files} file${done.files === 1 ? "" : "s"}`;
  const freed = `${project === null ? "Cleaned" : `${project}: let go of`}${count}${done.files === 0 && done.bytes === 0 ? "" : `: ${size(done.bytes)} freed`}${done.kept === null || (done.held?.length ?? 0) > 0 ? "" : `; ${done.kept}`}`;
  const held = heldText(done.held ?? []);
  const view = done.view;
  const room = `${size(view.free)} free on the cache's disk, Edit keeps ${size(view.keepFree)} free`;
  const leftoverDone = view.projects.filter((one) => one.state === "done" && one.copies >= 1_000_000);
  if (view.free >= view.keepFree) {
    if (leftoverDone.length === 0 && held.length === 0) return `${freed} · ${room}${done.bytes === 0 ? ": nothing needed to go, and projects in work keep their copies while there's room" : ""}`;
    if (held.length > 0) return [`${freed} · ${room}`, ...held].join("\n");
    // Done projects that survived a pass (#49): explain why they stayed (originals R2 hasn't confirmed yet, recent writes, uploads or pins).
    const heldBytes = leftoverDone.reduce((sum, one) => sum + one.copies, 0);
    return [
      `${freed} · ${room}`,
      `${size(heldBytes)} of done projects (${leftoverDone.length}) still kept: originals stay until R2 confirms them at size, uploads land, or files age past the recent-write window (edit cache lists each; edit cache clean --project <id> retries one).`,
    ].join("\n");
  }
  const kept = keptText(view);
  const lines = [`${freed} · ${room}`, ...held];
  if (kept.length > 0) lines.push("What's still here, and why:", ...kept);
  lines.push("edit cache shows each project · edit cache clean --project <id> lets one go now · --older-than 2d lets go what wasn't opened here in 2 days");
  return lines.join("\n");
}
