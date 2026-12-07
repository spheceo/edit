// `edit footage where|pull|evict <id>` (and `edit footage idle`), through this machine's running server
// (footage_map.ts has the rules):
//
//   where <id>   which machines hold the project's footage (their last heartbeats), and how much is here
//   pull <id>    its originals and whole proxies brought here now; `--wait` follows them until they're down
//   evict <id>   its footage here let go now, by the cleaner's rules (never while it's open or working, originals
//                only once R2 holds them)
//   idle         what a sweep of R2 would delete: footage no machine has read in 14 days (only a report: nothing is
//                deleted; admins only)

import { api, checkFlags, flags, resolveProject, table, thisMachine, wantHelp, width } from "./cli_client.ts";
import { heldText } from "./cli_cache.ts";

const gb = (bytes: number): string => `${(Math.max(0, bytes) / 1e9).toFixed(bytes < 10e9 ? 2 : 1)} GB`;
const ago = (at: number, now = Date.now()): string => {
  const seconds = Math.max(0, Math.round((now - at) / 1000));
  return seconds < 90 ? `${seconds}s ago` : seconds < 5400 ? `${Math.round(seconds / 60)}m ago` : `${Math.round(seconds / 3600)}h ago`;
};

export interface Pulling {
  total: number;
  done: number;
  files: number;
  error: string | null;
  finished: boolean;
  warning?: string;
}

export interface Footage {
  here: { bytes: number; complete: boolean };
  where: { machine: string; bytes: number; complete: boolean; lastSeen: number }[] | null;
  whereError: string | null;
  pulling: Pulling | null;
}

export const USAGE = "use edit footage where|pull|evict <project> [--json] (pull: --wait, --force), or edit footage idle [--fresh] [--json]";

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  const [what, query] = given.rest;
  const out = (value: unknown, text: string) => console.log(given.json ? JSON.stringify(value, null, 2) : text);
  if (what === "idle") {
    checkFlags(given, ["fresh"], USAGE);
    const report = await api<Record<string, unknown>>("GET", `/api/footage/idle${given.has("fresh") ? "?fresh=1" : ""}`);
    out(report, idleText(report));
    return;
  }
  if (what === undefined || query === undefined || !["where", "pull", "evict"].includes(what)) throw new Error(USAGE);
  checkFlags(given, what === "pull" ? ["wait", "force"] : [], USAGE);
  const project = await resolveProject(query);
  const path = `/api/projects/${encodeURIComponent(project.id)}/footage`;
  if (what === "where") {
    const footage = await api<Footage>("GET", `${path}/where`);
    out(footage, `${project.name}\n${whereText(footage)}`);
    return;
  }
  if (what === "evict") {
    const done = await api<{ freed: number; files: number; kept: string | null; held?: Parameters<typeof heldText>[0] }>("POST", `${path}/evict`);
    const held = heldText(done.held ?? []);
    out(done, [`${project.name}: ${done.files > 0 ? `let go of ${gb(done.freed)} (${done.files} files)` : "nothing let go"}${done.kept === null || held.length > 0 ? "." : `; ${done.kept}.`}`, ...held].join("\n"));
    return;
  }
  let state = await api<Pulling>("POST", `${path}/pull${given.has("force") ? "?force=1" : ""}`);
  const said = (one: Pulling) => (one.files === 0 ? "its originals are here; its proxies come down behind" : `${one.files} originals, ${gb(one.done)} of ${gb(one.total)}${one.finished ? (one.error === null ? ", done" : `, stopped: ${one.error}`) : ""}`);
  if (!given.has("wait")) {
    out(state, `${project.name}: ${said(state)}.${state.warning === undefined ? "" : ` ${state.warning}`}`);
    return;
  }
  // Followed until the originals are down (or it stopped): the server says how far it's got every few seconds.
  while (!state.finished) {
    if (!given.json) console.log(`${project.name}: ${said(state)}`);
    await new Promise((resolve) => setTimeout(resolve, 3_000));
    state = (await api<Footage>("GET", `${path}/where`)).pulling ?? { ...state, finished: true };
  }
  out(state, `${project.name}: ${said(state)}.`);
  if (state.error !== null) process.exitCode = 1;
}

/**
 * Which machines hold a project's footage, a line each: this machine by its own name with what it holds now (not its
 * last heartbeat's), the others as their heartbeats said.
 */
export function whereText(footage: Footage, room = width(), now = Date.now()): string {
  const name = thisMachine();
  const here = footage.here.bytes > 0 ? [{ machine: name, footage: gb(footage.here.bytes), all: footage.here.complete ? "yes" : "no", seen: "now" }] : [];
  const others = (footage.where ?? []).filter((one) => one.machine !== name).map((one) => ({ machine: one.machine, footage: gb(one.bytes), all: one.complete ? "yes" : "no", seen: ago(one.lastSeen, now) }));
  const rows = [...here, ...others];
  const unknown = footage.where === null ? [`Other machines: not known (${footage.whereError ?? "the farm didn't answer"}).`] : [];
  if (rows.length === 0) return [...unknown, "No machine holds any."].join("\n");
  return [table(rows, ["machine", "footage", "all", "seen"], ["machine"], room, [], ["machine"]), ...unknown].join("\n");
}

function idleText(report: Record<string, unknown>): string {
  const count = Number(report.count ?? 0);
  const bytes = Number(report.bytes ?? 0);
  const since = typeof report.trackingSince === "number" ? new Date(report.trackingSince).toISOString().slice(0, 10) : "?";
  const at = typeof report.at === "number" ? new Date(report.at).toISOString().slice(0, 16).replace("T", " ") : "?";
  const lines = [`R2 footage nobody has read in ${Number(report.idleDays ?? 14)} days: ${count} objects, ${gb(bytes)} (reads counted since ${since}; report of ${at} UTC). Nothing is deleted.`];
  const biggest = Array.isArray(report.biggest) ? (report.biggest as { key: string; bytes: number; lastUsed: number | null }[]) : [];
  if (biggest.length > 0) lines.push(table(biggest.map((one) => ({ key: one.key, size: gb(one.bytes), "last read": one.lastUsed === null ? "never seen" : ago(one.lastUsed) })), ["key", "size", "last read"], ["key"]));
  return lines.join("\n");
}
