// `edit wait` and `edit watches` (#38): the command waits so nobody writes a polling loop.
//
//   edit wait <render|export|review|full|task|agent|notes|idle|import|clean> [<project|task>] [--effect <name>] [--timeout 2h]
//             [--notify] [--then '<cmd>'] [--detach] [--json]
//   edit wait <key|task id>   what `edit jobs` lists by its key (a prefix too), or the task id `edit export` and `edit do`
//             answered (#98, Dec 4: `edit export --review` answered a task id nothing waited on, so an agent polled
//             `edit jobs` in a loop and stopped early twice on old rows); `edit wait export|review|agent <task id>` too
//   edit watches [rm <id>]
//
// It follows the server's `/api/wait` (waits.ts): one line on stdout once it's done (exit 0); at once, with the reason,
// when it fails or stalls (exit 1), when there's nothing to wait on (2), when the server stops and doesn't come back
// within half a minute (3), or at --timeout (4). A server that stops and comes back is said, and so is whether the
// work carried on. --notify tells the desktop how it ended, failures too; --then runs a command once it's done, with
// EDIT_* set; --detach leaves the wait to the server (a watch), which tells the desktop, and the shell returns.

import { api, apiHeaders, checkFlags, flags, health, resolveProject, resolveWriterScript, server, table, target, wantHelp } from "./cli_client.ts";
import * as events from "./events.ts";
import type { Outcome, What } from "./waits.ts";

const WHATS: readonly What[] = ["render", "renders", "export", "review", "full", "task", "agent", "notes", "feedback", "idle", "import", "script", "clean", "job"];

export const USAGE = `usage: edit wait <render|renders|export|review|full|task|agent|notes|feedback|idle|import|script|clean> [<project|script|task>] | edit wait <job key|task id> [--effect <name>] [--idle 30m] [--open] [--since 2h] [--timeout 8h] [--notify] [--then '<cmd>'] [--detach] [--json]`;

/**
 * The wait for a row `edit jobs` lists, by its key: those with a wait of their own by it (an export, a share, its
 * full-quality upload, a removal, an effect's render), the rest as a job (waits.ts "job").
 */
export function keyQuery(key: string): Record<string, string> {
  const [kind = "", project = "", ...parts] = key.split(":");
  const part = parts.join(":");
  if (kind === "export" && part === "") return { what: "export", project };
  if (kind === "share" && part === "") return { what: "review", project };
  if (kind === "full") return { what: "full", project };
  if (kind === "clean" && part === "") return { what: "clean", project };
  if (kind === "effect" && part !== "") return { what: "render", project, effect: part };
  return { what: "job", job: key };
}

/** The key of `edit jobs` that `ref` names, whole or as the start of only one; null when none does. */
export function jobKeyOf(ref: string, keys: readonly string[]): string | null {
  if (keys.includes(ref)) return ref;
  const found = keys.filter((key) => key.startsWith(ref));
  if (found.length > 1) throw new Error(`"${ref}" matches ${found.join(", ")}`);
  return found[0] ?? null;
}
export const WATCHES_USAGE = "usage: edit watches [rm <id>] [--json]";

/** Exit codes: done, failed or stalled, nothing to wait on, the server gone, timed out. */
export const EXIT = { done: 0, failed: 1, none: 2, gone: 3, timeout: 4 } as const;

/** What tests change: how long a stopped server has to come back, and how often it's looked for. */
export const timing = { backMs: 30_000, lookMs: 1_000 };

/** The flags of these commands that take a value, given as `--name value` (cli_client's `flags` knows `--name=value`). */
const VALUED = new Set(["--effect", "--timeout", "--then", "--since", "--idle"]);

/** `args` with this file's valued flags joined to their values, for `flags`. */
export function joined(args: string[]): string[] {
  const out: string[] = [];
  for (let at = 0; at < args.length; at++) {
    const arg = args[at]!;
    if (VALUED.has(arg) && at + 1 < args.length) out.push(`${arg}=${args[++at]!}`);
    else out.push(arg);
  }
  return out;
}

/** "2h", "90m", "1h30m", "45s", or seconds: milliseconds; null when it isn't one. */
export function duration(text: string): number | null {
  if (/^\d+(\.\d+)?$/u.test(text)) return Number(text) * 1000;
  const parts = [...text.matchAll(/(\d+(?:\.\d+)?)\s*(d|h|m|s)/gu)];
  if (parts.length === 0 || parts.map((one) => one[0]).join("") !== text.replace(/\s/gu, "")) return null;
  const unit = { d: 86_400_000, h: 3_600_000, m: 60_000, s: 1000 } as const;
  return parts.reduce((sum, one) => sum + Number(one[1]) * unit[one[2] as keyof typeof unit], 0);
}

/** Whether process `pid` is alive. */
export function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as { code?: string }).code === "EPERM";
  }
}

/**
 * Reads an NDJSON stream from the server, each line to `onLine` (true from it ends the read). Ends when the stream
 * does, the server's answer is a refusal (thrown, in its words), or `signal` aborts.
 */
export async function ndjson(url: string, onLine: (value: Record<string, unknown>) => boolean | void, signal?: AbortSignal): Promise<"ended" | "stopped"> {
  const response = await fetch(url, { headers: apiHeaders(), ...(signal === undefined ? {} : { signal }) });
  if (!response.ok || response.body === null) {
    const text = await response.text().catch(() => "");
    let said = text;
    try {
      said = (JSON.parse(text) as { error?: string }).error ?? text;
    } catch {
      // Plain words.
    }
    throw new Refused(said || `${response.status} from ${url}`);
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let left = "";
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return "ended";
      left += decoder.decode(value, { stream: true });
      let at: number;
      while ((at = left.indexOf("\n")) >= 0) {
        const one = left.slice(0, at).trim();
        left = left.slice(at + 1);
        if (one === "") continue;
        let parsed: Record<string, unknown>;
        try {
          parsed = JSON.parse(one) as Record<string, unknown>;
        } catch {
          continue;
        }
        if (onLine(parsed) === true) {
          void reader.cancel().catch(() => undefined);
          return "stopped";
        }
      }
    }
  } catch (error) {
    if (signal?.aborted === true) throw error;
    // The connection dropped (the server went): as ended.
    return "ended";
  }
}

/** The server refused the request (its words): nothing to retry. */
export class Refused extends Error {}

/** Waits for Edit to answer again on the target's port, up to `ms`; its pid when it did. */
export async function cameBack(ms: number): Promise<boolean> {
  const until = Date.now() + ms;
  while (Date.now() < until) {
    if ((await health(target.port, Math.max(1_000, Math.min(5_000, until - Date.now())))) !== null) return true;
    await Bun.sleep(timing.lookMs);
  }
  return false;
}

export interface Waited {
  code: number;
  outcome: Outcome;
}

/** What `waitOn` says as it goes (stderr by default; tests listen). */
export const out = { progress: (line: string): void => void process.stderr.write(`${line}\n`) };

/**
 * Follows one wait to its end, through a server that stops and comes back (said, and whether the work carried on).
 * The query is waits.ts `specOf`'s. `hear`: each status goes to it, not to `out.progress` (a command's own bar), and
 * the events beside them aren't said.
 */
export async function waitOn(query: Record<string, string>, timeoutMs: number | null, hear?: (status: Outcome) => void): Promise<Waited> {
  const timer = new AbortController();
  const deadline = timeoutMs === null ? null : setTimeout(() => timer.abort(), timeoutMs);
  let pid: number | null = null;
  let reason: string | null = null;
  let back = false;
  let said = "";
  let ended: Outcome | null = null;
  const since = query.since ?? String(Date.now());
  try {
    for (;;) {
      let base: string;
      try {
        base = (await server({ start: false })).base;
      } catch (error) {
        return { code: EXIT.gone, outcome: { state: "failed", line: (error as Error).message } };
      }
      const url = `${base}/api/wait?${new URLSearchParams({ ...query, since })}`;
      try {
        await ndjson(
          url,
          (line) => {
            const hello = line.hello as { pid?: number } | undefined;
            if (hello !== undefined) {
              if (pid !== null && hello.pid !== pid) back = true;
              if (back) out.progress(`${events.clock(Date.now())} edit: Edit is back (pid ${hello.pid ?? "?"}${pid === null ? "" : `, was ${pid}`})`);
              pid = typeof hello.pid === "number" ? hello.pid : pid;
              return;
            }
            const status = line.status as Outcome | undefined;
            if (status !== undefined && hear !== undefined) {
              back = false;
              hear(status);
              return;
            }
            if (status !== undefined) {
              const words = back ? `the work carried on: ${status.line}` : status.line;
              back = false;
              if (words !== said) out.progress(`${events.clock(Date.now())} ${words}`);
              said = words;
              return;
            }
            const event = line.event as events.EditEvent | undefined;
            if (event !== undefined) {
              if (event.kind === "server") reason = typeof event.data?.why === "string" ? event.data.why : event.text;
              if (hear === undefined) out.progress(events.line(event));
              return;
            }
            if (line.end !== undefined) {
              ended = line.end as Outcome;
              return true;
            }
          },
          timer.signal,
        );
      } catch (error) {
        if (timer.signal.aborted) return { code: EXIT.timeout, outcome: { state: "failed", line: `timed out${said ? `; still ${said}` : ""}` } };
        if (error instanceof Refused) return { code: EXIT.none, outcome: { state: "none", line: error.message } };
        // Not reachable at all: as if it ended.
      }
      if (ended !== null) {
        const outcome: Outcome = ended;
        // Lost to a restart: what was waited on didn't carry on.
        if (back && outcome.state === "none") return { code: EXIT.failed, outcome: { state: "failed", line: `the work didn't carry on after the restart: ${outcome.line}` } };
        return { code: outcome.state === "done" ? EXIT.done : outcome.state === "none" ? EXIT.none : EXIT.failed, outcome };
      }
      if (timer.signal.aborted) return { code: EXIT.timeout, outcome: { state: "failed", line: `timed out${said ? `; still ${said}` : ""}` } };
      // The stream ended with no end: the server stopped, or only the connection dropped (its process still there).
      if (pid !== null && alive(pid)) {
        await Bun.sleep(timing.lookMs);
        continue;
      }
      out.progress(`${events.clock(Date.now())} edit: Edit stopped${pid === null ? "" : ` (pid ${pid})`}${reason === null ? "" : `: ${reason}`}`);
      if (!(await cameBack(timing.backMs))) return { code: EXIT.gone, outcome: { state: "failed", line: `Edit stopped${pid === null ? "" : ` (pid ${pid})`}${reason === null ? "" : `: ${reason}`} and didn't come back within ${Math.round(timing.backMs / 1000)} s` } };
      back = true;
      reason = null;
    }
  } finally {
    if (deadline !== null) clearTimeout(deadline);
  }
}

/** A wait's `EDIT_*` for `--then`. */
export function thenEnv(query: Record<string, string>, name: string | null, outcome: Outcome): Record<string, string> {
  const data = outcome.data ?? {};
  const text = (value: unknown) => (typeof value === "string" ? value : typeof value === "number" ? String(value) : "");
  return {
    EDIT_WHAT: query.what ?? "",
    EDIT_STATE: outcome.state,
    EDIT_LINE: outcome.line,
    EDIT_PROJECT: query.project ?? "",
    EDIT_PROJECT_NAME: name ?? "",
    EDIT_TASK: text(data.task ?? query.task),
    EDIT_URL: text(data.url),
    EDIT_PATH: text(data.path),
    EDIT_VERSION: text(data.version),
  };
}

/** Tells the desktop how a wait ended (`--notify`). */
export function tell(what: string, name: string | null, outcome: Outcome): void {
  const of = name === null ? what : `${what} of ${name}`;
  events.notify(outcome.state === "done" ? `Edit: ${of} done` : `Edit: ${of} ${outcome.state === "none" ? "not running" : "failed"}`, outcome.line);
}


/** The first nonzero exit code in the order the waits were asked for (0: all done). */
export function firstNonzero(ended: readonly { code: number }[]): number {
  return ended.find((one) => one.code !== 0)?.code ?? 0;
}

/**
 * Waits on `query` as a command does: progress on stderr, the outcome's line on stdout (or JSON), the desktop told
 * with `notify`, `then` run once it's done. Its exit code.
 */
export async function waitAndSay(query: Record<string, string>, opts: { name?: string | null; timeoutMs?: number | null; notify?: boolean | "failure"; then?: string; json?: boolean }): Promise<number> {
  const { code, outcome } = await waitOn(query, opts.timeoutMs ?? null);
  const name = opts.name ?? null;
  if (opts.json === true) console.log(JSON.stringify({ ...outcome, code }, null, 2));
  else if (outcome.state === "done") console.log(outcome.line);
  else console.error(`edit: ${outcome.line}`);
  if (opts.notify === true || (opts.notify === "failure" && outcome.state !== "done")) tell(query.what ?? "wait", name, outcome);
  if (outcome.state === "done" && opts.then !== undefined) {
    const child = Bun.spawn(["/bin/sh", "-c", opts.then], { stdin: "inherit", stdout: "inherit", stderr: "inherit", env: { ...process.env, ...thenEnv(query, name, outcome) } });
    const status = await child.exited;
    if (status !== 0) return status;
  }
  return code;
}

/** The query for `edit wait <what> <ref>`: the project or Writer script resolved, or the task as given. */
async function queryOf(
  what: What,
  ref: string | undefined,
  opts: { effect?: string; idleMs?: number; open?: boolean; since?: number },
): Promise<{ query: Record<string, string>; name: string | null }> {
  if (what === "idle") return { query: { what }, name: null };
  if (what === "renders" && ref === undefined) return { query: { what }, name: null };
  if (ref === undefined) throw new Error(`name the ${what === "task" ? "task" : what === "script" ? "script" : what === "job" ? "job" : "project"}: ${USAGE}`);
  if (what === "task") return { query: { what, task: ref }, name: null };
  if (what === "job") return { query: keyQuery(ref), name: ref };
  if (what === "script") {
    const found = await resolveWriterScript(ref);
    return { query: { what, script: found.id }, name: found.title };
  }
  const extra: Record<string, string> = {
    ...(opts.effect === undefined ? {} : { effect: opts.effect }),
    ...(opts.idleMs === undefined ? {} : { idle_ms: String(opts.idleMs) }),
    ...(opts.open === true ? { open: "1" } : {}),
    ...(opts.since === undefined ? {} : { since: String(opts.since) }),
  };
  // For `notes` / `feedback`, accept both Edit video reviews and Writer script review links / script ids.
  if (what === "notes" || what === "feedback") {
    const writer = await resolveWriterScript(ref).catch(() => null);
    if (writer !== null && (/^https?:\/\/feedback\.[^/]+\/r\//iu.test(ref.trim()) || writer.editProject === null)) {
      return { query: { what, script: writer.id, ...extra }, name: writer.title };
    }
  }
  // The task id `edit export` or `edit do` answered stands for its project's export, share or turn.
  const found = await resolveProject(ref).catch((error: unknown) => {
    if ((what === "export" || what === "review" || what === "agent") && /^no project matches/u.test((error as Error).message)) return null;
    throw error;
  });
  if (found === null) return { query: { what: "task", task: ref }, name: null };
  return { query: { what, project: found.id, ...extra }, name: found.name };
}

type Watch = { id: string; title: string; made: number; line?: string; notify: boolean };

/** Runs `edit wait …` or `edit watches …` (`args[0]` is which); exits with the wait's code. */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(joined(rest));
  try {
    if (wantHelp(given)) {
      console.log(command === "watches" ? WATCHES_USAGE : USAGE);
      return;
    }
    if (command === "watches") checkFlags(given, [], WATCHES_USAGE);
    else checkFlags(given, ["effect", "timeout", "then", "since", "idle", "open", "notify", "detach"], USAGE);
    // Never starts a server: there's nothing to wait on in one that wasn't running.
    try {
      await server({ start: false });
    } catch (error) {
      console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
      process.exit(EXIT.gone);
    }
    if (command === "watches") {
      const [what, id] = given.rest;
      if (what === "rm") {
        if (id === undefined) throw new Error("edit watches rm <id>");
        const done = await api<{ removed: string }>("DELETE", `/api/watches/${encodeURIComponent(id)}`);
        console.log(given.json ? JSON.stringify(done) : `Removed watch ${done.removed}`);
        return;
      }
      if (what !== undefined) throw new Error(WATCHES_USAGE);
      const { watches } = await api<{ watches: Watch[] }>("GET", "/api/watches");
      const ago = (ms: number) => `${Math.max(1, Math.round((Date.now() - ms) / 60_000))} min`;
      console.log(given.json ? JSON.stringify(watches, null, 2) : watches.length === 0 ? "No watches (edit wait … --detach --notify makes one)" : table(watches.map((one) => ({ id: one.id, watching: one.title, for: ago(one.made), now: one.line ?? "" })), ["id", "watching", "for", "now"], ["now", "watching"]));
      return;
    }
    let [what, ...refs] = given.rest;
    let ref = refs[0];
    if (what === undefined) throw new Error(USAGE);
    // `edit wait <key|task id>`: a row edit jobs lists, else a task.
    if (!(WHATS as readonly string[]).includes(what)) {
      if (ref !== undefined) throw new Error(USAGE);
      const { jobs } = await api<{ jobs: { key: string }[] }>("GET", "/api/host/jobs");
      const key = jobKeyOf(what, jobs.map((one) => one.key));
      [what, ref] = key === null ? ["task", what] : ["job", key];
    }
    const effect = given.get("effect");
    if (effect !== undefined && what !== "render") throw new Error("--effect goes with edit wait render");
    const idleText = given.get("idle");
    const idleMs = idleText === undefined ? undefined : duration(idleText);
    if (idleMs === null && idleText !== undefined) throw new Error(`--idle ${idleText}: say it as 30m, 1h, 45m or 0`);
    if ((idleMs !== undefined || given.has("open")) && what !== "notes" && what !== "feedback") throw new Error("--idle and --open go with edit wait feedback or edit wait notes");
    const sinceText = given.get("since");
    let since: number | undefined;
    if (sinceText !== undefined) {
      const back = duration(sinceText);
      if (back === null) throw new Error(`--since ${sinceText}: say it as 30m, 2h or 1d`);
      since = Date.now() - back;
    }
    const timeoutText = given.get("timeout");
    const timeoutMs = timeoutText === undefined ? null : duration(timeoutText);
    if (timeoutMs === null && timeoutText !== undefined) throw new Error(`--timeout ${timeoutText}: say it as 2h, 90m, 1h30m or 45s`);
    const then = given.get("then");
    const makeQuery = (one: string | undefined) =>
      queryOf(what as What, one, {
        ...(effect === undefined ? {} : { effect }),
        ...(idleMs === undefined || idleMs === null ? {} : { idleMs }),
        ...(given.has("open") ? { open: true } : {}),
        ...(since === undefined ? {} : { since }),
      });
    if (refs.length > 1) {
      if (what === "task" || what === "job" || what === "script" || what === "idle") throw new Error(`one ${what} at a time: ${USAGE}`);
      if (given.has("detach")) throw new Error("several projects can't go with --detach: make one watch for each");
      if (then !== undefined) throw new Error("--then goes with one wait, not several projects: its EDIT_* would be ambiguous");
      const waits = refs.map(async (one) => {
        const { query, name } = await makeQuery(one);
        // Progress callbacks are swallowed here: concurrent waits never write interleaved progress lines. Each end is
        // written as one whole line, prefixed with the project it belongs to.
        const { code, outcome } = await waitOn(query, timeoutMs, () => {});
        const shown = name ?? one;
        if (given.json) console.log(JSON.stringify({ project: shown, ...outcome, code }, null, 2));
        else if (outcome.state === "done") console.log(`${shown}: ${outcome.line}`);
        else console.error(`edit: ${shown}: ${outcome.line}`);
        if (given.has("notify")) tell(query.what ?? "wait", name, outcome);
        return { one, code };
      });
      const ended = await Promise.all(waits);
      const code = firstNonzero(ended);
      if (code !== 0) process.exit(code);
      return;
    }
    const { query, name } = await makeQuery(ref);
    if (given.has("detach")) {
      if (then !== undefined) throw new Error("--then runs in this shell, so it can't go with --detach (--notify tells you instead)");
      const watch = await api<Watch>("POST", "/api/watches", { ...query, since: since ?? Date.now(), notify: given.has("notify"), ...(timeoutMs === null ? {} : { until: Date.now() + timeoutMs }) });
      console.log(given.json ? JSON.stringify(watch, null, 2) : `Watching ${watch.title} (watch ${watch.id})${watch.notify ? ": the desktop is told when it's done or fails" : ""}. edit watches lists it; edit watches rm ${watch.id} ends it`);
      return;
    }
    const code = await waitAndSay(query, { name, timeoutMs, notify: given.has("notify"), ...(then === undefined ? {} : { then }), json: given.json });
    if (code !== 0) process.exit(code);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(EXIT.none);
  }
}
