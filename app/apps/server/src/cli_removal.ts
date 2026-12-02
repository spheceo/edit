// `edit removal` (#46, Dec 2: a removal `edit jobs` listed as running answered "no job" to `edit jobs cancel`, and the
// only way to stop it was the chat's Stop route, found in the binary's strings). The same server paths as the chat's
// waiting row (removal_schedule.ts, background.ts), so the app and the command stop and start it alike:
//
//   edit removal status <project>   what runs (their watermarks, subtitles, text), pieces done, out, waiting and
//                                   failed, the Stop if there is one, and what an export still waits on
//   edit removal stop <project>     the chat's Stop: nothing more is done, what's cleaned is kept; said how many
//   edit removal start <project> [--kinds watermarks,subtitles,text]
//                                   going again on the whole project: the parts its channel is taught, or those named

import { api, cancelWords, flags, resolveProject } from "./cli_client.ts";

type Row = { key: string; what: "watermark" | "blur"; name: string; from: number; to: number; state: string; why?: string };
type Status = {
  pieces: Row[];
  background: { label: string; done: number; total: number; started_at: number } | null;
  stopped: boolean;
  runs: string[];
  out: Record<string, number | string[]>;
};

const USAGE = "usage: edit removal status|stop|start <project> [--kinds watermarks,subtitles,text]";

const count = (rows: Row[], state: string) => rows.filter((row) => row.state === state).length;

/** The status's lines: what runs, then each worker's pieces by state, then the ones that failed and why. */
export function statusLines(name: string, status: Status): string[] {
  const head = status.background !== null ? `${status.background.label} · ${status.background.done} of ${status.background.total} pieces` : status.runs.length > 0 ? "Nothing out now" : "Nothing runs";
  const lines = [`${name}: ${head}`, `Runs: ${status.runs.length > 0 ? status.runs.join(", ") : "nothing"}${status.stopped ? " (stopped by the person; only what's asked since runs)" : ""}`];
  for (const [what, label] of [["watermark", "Watermarks"], ["blur", "Text blurs"]] as const) {
    const rows = status.pieces.filter((row) => row.what === what);
    if (rows.length === 0) continue;
    const states = ["done", "running", "queued", "waiting", "failed", "none"].map((state) => [state, count(rows, state)] as const).filter(([, n]) => n > 0);
    lines.push(`${label}: ${states.map(([state, n]) => `${n} ${state === "none" ? "with no mark" : state}`).join(", ")}`);
  }
  const failed = status.pieces.filter((row) => row.state === "failed");
  for (const row of failed.slice(0, 10)) lines.push(`  failed: ${row.name} ${Math.round(row.from)}–${Math.round(row.to)} s${row.why ? ` (${row.why})` : ""}`);
  if (failed.length > 10) lines.push(`  and ${failed.length - 10} more failed`);
  return lines;
}

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  const [action, which] = given.rest;
  if (which === undefined || !["status", "stop", "start"].includes(action ?? "")) throw new Error(USAGE);
  const project = await resolveProject(which);
  const at = `/api/projects/${encodeURIComponent(project.id)}`;
  const out = (value: unknown, text: string) => console.log(given.json ? JSON.stringify(value, null, 2) : text);
  const name = `${project.name} (${project.shortId})`;
  if (action === "status") {
    const status = await api<Status>("GET", `${at}/removal`);
    return out(status, statusLines(name, status).join("\n"));
  }
  if (action === "stop") {
    // The chat's own Stop: the same route, the same words of what it kept.
    const done = await api<{ said?: { kept?: string; dropped?: string } }>("POST", `${at}/background/removal/stop`);
    return out(done, `Stopped removal on ${name}${cancelWords(done.said ?? {})}. It starts again only when asked (edit removal start, or the agent).`);
  }
  const kinds = given.get("kinds")?.split(",").map((one) => one.trim()).filter(Boolean);
  const done = await api<{ runs: string[]; done: number; out: number; waiting: number; why: string | null }>("POST", `${at}/removal/start`, kinds === undefined ? {} : { kinds });
  const progress = [done.out > 0 ? `${done.out} piece${done.out === 1 ? "" : "s"} out` : "", done.done > 0 ? `${done.done} done` : "", done.why ?? (done.waiting > 0 ? `${done.waiting} waiting` : "")].filter(Boolean).join(", ");
  out(done, `Removal going on ${name}: ${kinds?.join(", ") ?? "what its channel is taught"}, the whole project${progress === "" ? "" : `; ${progress}`}`);
}
