// The farm's `edit` commands (farm/, Convex's editFarm.ts). `edit export` and
// `edit do` run on this machine (farm/here.ts); only `--on <machine>` or
// `--anywhere` (any free machine) sends them to the farm (Sphe, Dec 2: going to
// any free machine "by default it should be off and only on as an option"), and
// with the farm not there that's refused, never run here instead. Each
// task-making one answers at once with the task's id, so many can be sent in a row, and
// `--wait` follows it to the end (cli_wait.ts: a review's through its
// full-quality upload unless `--wait=review`); `--notify` tells the desktop
// how it ended, and without `--wait` leaves the waiting to the server.
//
//   edit export <id> [--review] [--on <machine> | --anywhere] [--wait[=review|full]] [--out <dir>] [--notify]
//                                          an export waited for lands in --out (implies --wait), a bar showing how far
//                                          it is; made on another machine, it's fetched from the cloud here (into a
//                                          fresh temp folder without --out)
//   edit do <id> "<instruction>"|@file|- [--budget <usd>] [--model <name>] [--effort <level>] [--on <machine> | --anywhere] [--wait] [--notify] [--hold-narration]
//   edit tasks [-f] [--all]                the queue (yours; everyone's for an admin with --all), live with -f
//   edit task <id> [logs [-f]|cancel|retry|move <machine>]
//   edit machines                          load, idle, power, encoders, footage held, build, what runs, up or down
//   edit machine <name> kick|unkick|drain|undrain|rename <new>   kick also signs it out of Edit; unkick (admins) lets it back
//   edit on <machine> <command…>           any edit command (or `sh …`) on that machine; admins only
//
// `--json` prints what the server answered instead of a table.

import { ago as agoWord, api, checkFlags, flags, outDir, progress, resolveProject, table, turnWords, wantHelp, width } from "./cli_client.ts";
import * as fs from "node:fs";

import { bringExport, shareOf } from "./cli_make.ts";
import { tell, waitAndSay, waitOn } from "./cli_wait.ts";
import { leftWords, withoutShare } from "./progress.ts";
import { agentStep } from "./turn_status.ts";

/** How often `-f` and `--wait` look again. */
const FOLLOW_MS = 2_000;

export type Task = {
  taskId: string;
  shortId: string;
  kind: string;
  projectId: string | null;
  projectName: string | null;
  what: string;
  state: string;
  machine: string | null;
  pinned: string | null;
  progress: number;
  step: string | null;
  why: string | null;
  error: string | null;
  attempts: number;
  owner: string;
  createdAt: number;
  startedAt: number | null;
  endedAt: number | null;
  chunks: { total: number; done: number; running: number; machines: number } | null;
  result?: string | null;
  children?: Task[];
  /** Its place in its machine's line, in words ("2nd on kenobi, after l6ihm · starts ~12 min"; farm/queue.ts). */
  place?: string;
  /** An agent task's model, effort, budget and spend (farm/routes.ts `withTurn`). */
  turn?: { model: string | null; effort: string | null; budget_usd: number | null; spent_usd: number | null };
};
export type Machine = {
  machineId: string;
  name: string;
  owner: string;
  mine: boolean;
  status: string;
  kind: string;
  build: string;
  platform: string;
  cores: number;
  memoryBytes: number;
  gpu: string | null;
  encoders: string[];
  claude: boolean;
  lastSeen: number;
  headroom: { idleSeconds: number; userActive: boolean; load: number; trend: string; availableBytes: number; memory: string; power: string } | null;
  footage: { totalBytes: number; projects: { id: string; bytes: number; complete: boolean }[] };
  running: { shortId: string; kind: string; what: string; progress: number }[];
};

import { budgetProblem } from "./turn_budget.ts";

const ENDED = new Set(["done", "failed", "cancelled"]);

const ago = (ms: number | null): string => (ms === null ? "" : `${agoWord(ms)} ago`);
const gb = (bytes: number) => (bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.round(bytes / 1e6)} MB`);
const pct = (fraction: number) => `${Math.round(fraction * 100)}%`;

/** Where a task is, in words: its machine, its chunks' machines, or why it waits. */
export function where(t: Task): string {
  if (t.chunks !== null && t.state === "running") return `${t.chunks.done}/${t.chunks.total} chunks on ${t.chunks.machines} machine${t.chunks.machines === 1 ? "" : "s"}`;
  if (t.state === "queued") return t.why ?? "waiting for a machine";
  if (t.place !== undefined) return t.place;
  if (t.state === "placed") return `next on ${t.machine ?? "?"}`;
  return t.machine ?? (t.pinned !== null ? `for ${t.pinned}` : "");
}

/** " · 6 min left", at its pace since it started (progress.ts); "" before it can tell. */
function left(t: Task): string {
  const words = leftWords(t.progress, t.startedAt);
  return words === "" ? "" : ` · ${words.replace(/^about /u, "")}`;
}

/**
 * A running task's progress in words: its share done, its step and time left; an agent's turn, which has no measure of
 * how far it is, how long it has run and the agent's latest words instead (#44: a fixed 10% and a time left that grew).
 */
export function progressWords(t: Task, most = 30): string {
  if (t.kind === "agent") return agentStep(t);
  return `${pct(t.progress)}${t.step ? ` ${withoutShare(t.step).slice(0, most)}` : ""}${left(t)}`;
}

export function taskRows(tasks: Task[]): Record<string, unknown>[] {
  return tasks.map((t) => ({
    id: t.shortId,
    kind: t.kind,
    project: t.projectName ?? t.projectId ?? "",
    what: t.what,
    state: t.state === "failed" && t.error ? `failed: ${t.error}` : t.state,
    where: where(t),
    progress: t.state === "running" ? progressWords(t, 200) : t.state === "done" ? "100%" : "",
    when: ago(t.endedAt ?? t.startedAt ?? t.createdAt),
    turn: t.turn === undefined ? "" : turnWords(t.turn),
  }));
}

/** `edit tasks` (and a task's parts): a line each; its project and instruction cut first, its turn and machine left out before wrapping. */
export function tasksTable(tasks: Task[], room = width(), columns = ["id", "kind", "project", "what", "state", "where", "progress", "when", "turn"]): string {
  return table(taskRows(tasks), columns, ["project", "what", "where", "progress", "state", "turn"], room, ["turn", "where", "what"], ["where"]);
}

export function machineRows(machines: Machine[]): Record<string, unknown>[] {
  return machines.map((m) => {
    const room = m.headroom;
    return {
      id: m.machineId.slice(0, 8),
      machine: `${m.name}${m.mine ? "" : ` (${m.owner})`}`,
      state: m.status,
      load: room === null ? "" : `${room.load.toFixed(1)}/${m.cores} ${room.trend}`,
      idle: room === null ? "" : room.userActive ? "in use" : room.idleSeconds >= 60 ? `${Math.round(room.idleSeconds / 60)} min` : `${Math.round(room.idleSeconds)} s`,
      memory: room === null ? gb(m.memoryBytes) : `${gb(room.availableBytes)} free${room.memory === "ok" ? "" : ` (${room.memory})`}`,
      power: room?.power ?? "",
      encoders: m.encoders.join(","),
      footage: m.footage.totalBytes > 0 ? `${gb(m.footage.totalBytes)} · ${m.footage.projects.length}` : "",
      build: m.build,
      running: m.running.map((r) => `${r.kind} ${r.shortId}${r.kind === "agent" ? "" : ` ${pct(r.progress)}`}`).join(", "),
      seen: m.status === "down" ? ago(m.lastSeen) : "",
    };
  });
}

/** `edit machines`: a line each; what each runs and its name cut first, its encoders, build, power and load left out before wrapping. */
export function machinesTable(machines: Machine[], room = width()): string {
  if (machines.length === 0) return "No machines yet: a signed-in, installed Edit joins by itself.";
  return table(machineRows(machines), ["id", "machine", "state", "load", "idle", "memory", "power", "encoders", "footage", "build", "running", "seen"], ["machine", "running", "memory"], room, ["encoders", "build", "power", "load", "footage", "seen", "running"], ["machine"]);
}

function print(json: boolean, value: unknown, human: () => string): void {
  console.log(json ? JSON.stringify(value, null, 2) : human());
}

function resultLine(result: string | null): string {
  if (result === null) return "done";
  try {
    const value = JSON.parse(result) as Record<string, unknown> | null;
    if (value === null) return "done";
    const said = [value.url, value.path, value.said].find((one) => typeof one === "string");
    return typeof said === "string" ? said : result;
  } catch {
    return result;
  }
}

/**
 * How far `--wait` follows a task: its end, or a review's on through its full-quality upload (the default for a
 * review; `--wait=review` stops at the link); false without it.
 */
export function waitOf(kind: "export" | "review" | "agent", given: { has(name: string): boolean; get(name: string): string | undefined }): false | "task" | "full" {
  if (!given.has("wait")) return false;
  const said = given.get("wait");
  if (said === undefined) return kind === "review" ? "full" : "task";
  if (said === "review" && kind === "review") return "task";
  if (said === "full" && kind === "review") return "full";
  throw new Error(kind === "review" ? "--wait, --wait=review (the link) or --wait=full (its full-quality file too)" : "--wait follows it to its end");
}

/**
 * A task of `kind` on `project`, here or on the farm, followed to its end with `wait`. An export followed to its end
 * lands in `out` (a folder; none: where Edit put it, or a fresh temp folder when another machine made it, fetched from
 * the cloud), its path printed; `alone`: the only one this command follows, its progress a bar.
 */
async function create(kind: "export" | "review" | "agent", project: string, instruction: string | undefined, on: string | undefined, wait: false | "task" | "full", json: boolean, turn: { model?: string; effort?: string; budget?: number } = {}, notify = false, anywhere = false, bring: { out: string | undefined; alone: boolean; to?: string; replace?: boolean } = { out: undefined, alone: true }, into?: string): Promise<void> {
  // A full id that isn't here is still sent (a prod project from a dev Edit, a cloud one not brought here yet).
  const id = await resolveProject(project).then(
    (found) => found.id,
    (error: unknown) => {
      if (/^p\d+-\d+$/.test(project)) return project;
      throw error;
    },
  );
  const since = String(Date.now());
  const made = await api<{ taskId: string; shortId: string; state: string; machine: string | null; why: string | null; here?: string }>("POST", "/api/farm/tasks", { kind, project: id, ...(instruction === undefined ? {} : { instruction }), ...(on === undefined ? {} : { on }), ...(anywhere ? { anywhere: true } : {}), ...(into === undefined ? {} : { into }), ...turn });
  // Run on this machine (farm/here.ts): said plainly, on stderr when the wait's line is what stdout carries.
  const here = made.here === undefined ? null : `${made.shortId}  running on this machine (${made.machine ?? "here"})${made.here === "" ? "" : `: ${made.here}`}`;
  if (!wait || json) print(json && !wait, made, () => here ?? `${made.shortId}  ${made.state === "placed" ? `on ${made.machine}` : (made.why ?? made.state)}`);
  else if (here !== null) console.error(`edit: ${here}`);
  const full = kind === "review" ? { what: "full", project: id, since } : null;
  // A task here is waited on as the app's own export, share or turn (waits.ts reads the task first), so a wait
  // carries on through a restart; a farm task by its id.
  const task: Record<string, string> = made.here === undefined ? { what: "task", task: made.taskId } : { what: kind, project: id, since };
  // --notify alone: the server waits (a watch) and tells the desktop, the shell goes on (cli_wait.ts).
  if (!wait && notify) {
    const watch = await api<{ id: string }>("POST", "/api/watches", { ...(full ?? task), since: Date.now(), notify: true });
    if (!json) console.error(`edit: the desktop is told when it's done or fails (watch ${watch.id}: edit watches)`);
    return;
  }
  if (!wait) return;
  if (kind === "export") return exportHere(id, made, task, json, notify, bring);
  // The task to its end, its progress said as it goes; a review's then on to its Download button's file.
  let code = await waitAndSay(task, { notify: notify && (wait === "full" ? "failure" : true), json });
  if (code === 0 && wait === "full" && full !== null) code = await waitAndSay(full, { notify, json });
  if (code !== 0) process.exit(code);
}

/** An export followed to its end (`create`), its file then put in `bring.out` here, or left where Edit made it here. */
async function exportHere(id: string, made: { shortId: string; machine: string | null }, task: Record<string, string>, json: boolean, notify: boolean, bring: { out: string | undefined; alone: boolean; to?: string; replace?: boolean }): Promise<void> {
  const bar = progress();
  const hear = (share: number | null, line: string) => (bring.alone ? bar.say(share, line) : console.error(`${made.shortId}  ${line}`));
  const { code, outcome } = await waitOn(task, null, (status) => hear(shareOf(status.data), status.line));
  bar.end();
  const said = typeof outcome.data?.path === "string" ? outcome.data.path : null;
  if (code !== 0 || said === null) {
    const failed = code !== 0 ? outcome : { ...outcome, state: "failed" as const, line: `${made.shortId} ended without a file: ${outcome.line}` };
    console.error(`edit: ${failed.line}`);
    if (notify) tell("export", null, failed);
    process.exit(code !== 0 ? code : 1);
  }
  const file = bring.out === undefined && fs.existsSync(said) ? said : await bringExport(id, said, outDir({ get: (name) => (name === "out" ? bring.out : undefined) }, `export-${made.shortId}`), hear, made.machine ?? undefined);
  bar.end();
  if (bring.to !== undefined) {
    hear(null, "uploading to Drive");
    const uploaded = await api<{ file_id: string; url: string; name: string }>("POST", `/api/projects/${encodeURIComponent(id)}/exports/drive`, { path: file, folder: bring.to, replace: bring.replace === true }).catch((error: unknown) => {
      console.error(`edit: exported to ${file}, but the Drive upload failed: ${(error as Error).message}`);
      process.exit(1);
    });
    if (notify) tell("export", null, { ...outcome, line: uploaded.url });
    console.log(json ? JSON.stringify({ ...outcome, data: { ...outcome.data, path: file, drive: uploaded }, code: 0 }, null, 2) : uploaded.url);
    return;
  }
  if (notify) tell("export", null, { ...outcome, line: file });
  console.log(json ? JSON.stringify({ ...outcome, data: { ...outcome.data, path: file }, code: 0 }, null, 2) : file);
}

/** `edit do`'s --budget (US dollars), --model and --effort, checked (the model and effort by the server, against Claude Code's list: `edit models`). */
export function turnFlags(given: { get(name: string): string | undefined; has?(name: string): boolean }): { model?: string; effort?: string; budget?: number; hold_narration?: boolean } {
  const model = given.get("model");
  const effort = given.get("effort");
  const usd = given.get("budget");
  const budget = usd === undefined ? undefined : Number(usd.replace(/^\$/u, ""));
  if (budget !== undefined) {
    const problem = budgetProblem(budget);
    if (problem !== null) throw new Error(`--budget is ${problem}, not ${usd}`);
  }
  return { ...(model === undefined ? {} : { model }), ...(effort === undefined ? {} : { effort }), ...(budget === undefined ? {} : { budget }), ...(given.has?.("hold-narration") === true ? { hold_narration: true } : {}) };
}

const FARM_USAGE: Record<string, string> = {
  export: "usage: edit export <project> [<project2> …] [--review [--into <review link or id>]] [--to <drive folder> [--replace]] [--on <machine> | --anywhere] [--wait[=review|full]] [--out <dir>] [--notify] [--json]",
  do: 'usage: edit do <project> "<instruction>"|@file|- [--budget <usd>] [--model <name>] [--effort low|medium|high|xhigh|max] [--on <machine> | --anywhere] [--wait] [--notify] [--hold-narration] [--json]',
  tasks: "usage: edit tasks [-f|--follow] [--all] [--json]",
  task: "usage: edit task <id> [logs [-f]|cancel|retry|move <machine>] [--json]",
  machines: "usage: edit machines [--json]",
  machine: "usage: edit machine <name> kick|unkick|drain|undrain|rename <new> [--json]",
  on: "usage: edit on <machine> <command…>  (an edit command, or sh …)",
};

/** Runs one of the farm's `edit` commands (`args[0]` is its name). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  // `edit on <machine> <cmd…>` forwards flags to the remote machine; only handle `--help`/`-h` before `<machine>`.
  if (command === "on" && (rest[0] === "--help" || rest[0] === "-h")) {
    console.log(FARM_USAGE.on);
    return;
  }
  const given = flags(rest);
  const words = given.rest;
  try {
    const usage = FARM_USAGE[command ?? ""];
    if (command !== "on" && usage !== undefined && wantHelp(given)) {
      console.log(usage);
      return;
    }
    switch (command) {
      case "export": {
        checkFlags(given, ["review", "into", "to", "replace", "on", "anywhere", "wait", "notify", "out", "o"], FARM_USAGE.export!);
        if (words[0] === undefined) throw new Error(FARM_USAGE.export!);
        const kind = given.has("review") ? "review" : "export";
        const out = given.get("out") ?? given.get("o");
        if (out !== undefined && kind === "review") throw new Error("--out is for an export's file; a review's is its link (edit export <id> --out <dir> for the file)");
        const into = given.get("into");
        if (into !== undefined && kind !== "review") throw new Error("--into is for a review (edit export <id> --review --into <review link or id>)");
        const to = given.get("to");
        if (to !== undefined && kind !== "export") throw new Error("--to is for a plain export (a review's file is its link)");
        if (given.has("replace") && to === undefined) throw new Error("--replace goes with --to <drive folder>");
        // --out: followed to its end, its file put there.
        const wait = (out !== undefined || to !== undefined) && !given.has("wait") ? "task" : waitOf(kind, given);
        // Several projects: a task each, sent together, each followed on its own (#40: "queue up both exports").
        await Promise.all(words.map((project) => create(kind, project, undefined, given.get("on"), wait, given.json, {}, given.has("notify"), given.has("anywhere"), { out, alone: words.length === 1, to, replace: given.has("replace") }, into)));
        return;
      }
      case "do": {
        checkFlags(given, ["budget", "model", "effort", "on", "anywhere", "wait", "notify", "hold-narration"], FARM_USAGE.do!);
        if (words[0] === undefined || words.length < 2) throw new Error(FARM_USAGE.do!);
        if (given.has("hold-narration")) {
          const found = await resolveProject(words[0]);
          await api("POST", `/api/projects/${encodeURIComponent(found.id)}/narration-hold`, { hold: true });
        }
        const said = words.slice(1).join(" ");
        const instruction = said === "-" ? await Bun.stdin.text() : words.length === 2 && said.startsWith("@") ? fs.readFileSync(said.slice(1), "utf8") : said;
        await create("agent", words[0], instruction, given.get("on"), waitOf("agent", given), given.json, turnFlags(given), given.has("notify"), given.has("anywhere"));
        return;
      }
      case "tasks": {
        checkFlags(given, ["f", "follow", "all"], FARM_USAGE.tasks!);
        const live = rest.includes("-f") || given.has("follow");
        const path = `/api/farm/tasks${given.has("all") ? "?all=1" : ""}`;
        // -f: ends with Ctrl-C.
        for (;;) {
          const tasks = await api<Task[]>("GET", path);
          const out = given.json ? JSON.stringify(tasks, null, 2) : tasks.length === 0 ? "No tasks." : tasksTable(tasks);
          if (live && process.stdout.isTTY) process.stdout.write("\x1b[2J\x1b[H");
          console.log(out);
          if (!live) return;
          await Bun.sleep(FOLLOW_MS);
        }
      }
      case "task": {
        checkFlags(given, ["f", "follow"], FARM_USAGE.task!);
        const ref = words[0];
        const action = words[1];
        if (ref === undefined) throw new Error(FARM_USAGE.task!);
        const at = `/api/farm/tasks/${encodeURIComponent(ref)}`;
        if (action === undefined) {
          const task = await api<Task>("GET", at);
          print(given.json, task, () =>
            [
              `${task.shortId}  ${task.kind}  ${task.state}  ${where(task)}`,
              `${task.projectName ?? task.projectId ?? ""}: ${task.what}`,
              task.state === "running" ? progressWords(task, 200) : "",
              task.turn === undefined ? "" : `turn: ${turnWords(task.turn) || "the project's own model and effort"}`,
              task.error ? `error: ${task.error}` : "",
              task.result ? `result: ${resultLine(task.result)}` : "",
              task.children && task.children.length > 0 ? `\n${tasksTable(task.children, width(), ["id", "what", "state", "where", "progress", "when"])}` : "",
            ]
              .filter(Boolean)
              .join("\n"),
          );
          return;
        }
        if (action === "logs") {
          const live = rest.includes("-f") || given.has("follow");
          let after = 0;
          // -f: ends when the task has ended and its last lines are out, or with Ctrl-C.
          for (;;) {
            const lines = await api<{ at: number; machine: string; line: string }[]>("GET", `${at}/logs?after=${after}`);
            for (const one of lines) console.log(given.json ? JSON.stringify(one) : `${new Date(one.at).toISOString().slice(11, 19)} ${one.machine}  ${one.line}`);
            if (lines.length > 0) after = lines.at(-1)!.at;
            if (!live) return;
            if (lines.length === 0 && ENDED.has((await api<Task>("GET", at)).state)) return;
            await Bun.sleep(FOLLOW_MS);
          }
        }
        if (action === "cancel" || action === "retry") {
          const done = await api<{ shortId: string; state: string }>("POST", `${at}/${action}`, {});
          print(given.json, done, () => `${done.shortId} ${done.state}`);
          return;
        }
        if (action === "move") {
          if (words[2] === undefined) throw new Error("edit task <id> move <machine>");
          const done = await api<{ shortId: string; state: string; machine: string; why: string | null }>("POST", `${at}/move`, { machine: words.slice(2).join(" ") });
          print(given.json, done, () => `${done.shortId} → ${done.machine}${done.why ? ` (${done.why})` : ""}`);
          return;
        }
        throw new Error(`edit task <id> logs|cancel|retry|move <machine>, not ${action}`);
      }
      case "machines": {
        checkFlags(given, [], FARM_USAGE.machines!);
        const machines = await api<Machine[]>("GET", "/api/farm/machines");
        print(given.json, machines, () => machinesTable(machines));
        return;
      }
      case "machine": {
        checkFlags(given, [], FARM_USAGE.machine!);
        const [name, action, ...more] = words;
        if (name === undefined || action === undefined || !["kick", "unkick", "drain", "undrain", "rename"].includes(action)) throw new Error(FARM_USAGE.machine!);
        if (action === "rename" && more.length === 0) throw new Error("edit machine <name> rename <new name>");
        const done = await api<{ name: string; status: string }>("POST", `/api/farm/machines/${encodeURIComponent(name)}/${action}`, action === "rename" ? { name: more.join(" ") } : {});
        print(given.json, done, () => `${done.name}: ${done.status}`);
        return;
      }
      case "on": {
        // Everything after the machine's name is the command there, as typed.
        const [name, ...there] = rest;
        if (name === undefined || there.length === 0) throw new Error("edit on <machine> <command…>  (an edit command, or sh …)");
        const done = await api<{ machine: string; output: string; state: string }>("POST", "/api/farm/on", { machine: name, args: there });
        process.stdout.write(done.output.endsWith("\n") ? done.output : `${done.output}\n`);
        if (done.state !== "complete") process.exit(1);
        return;
      }
      default:
        throw new Error(`not a farm command: ${command}`);
    }
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}
