// The farm's `edit` commands (farm/, Convex's editFarm.ts): each task-making
// one answers at once with the task's id, so many can be sent in a row, and
// `--wait` follows it to the end.
//
//   edit export <id> [--review] [--on <machine>] [--wait]
//   edit do <id> "<instruction>" [--on <machine>] [--wait]
//   edit tasks [-f] [--all]                the queue (yours; everyone's for an admin with --all), live with -f
//   edit task <id> [logs [-f]|cancel|retry|move <machine>]
//   edit machines                          load, idle, power, encoders, footage held, build, what runs, up or down
//   edit machine <name> kick|unkick|drain|undrain|rename <new>   kick also signs it out of Edit; unkick (admins) lets it back
//   edit on <machine> <command…>           any edit command (or `sh …`) on that machine; admins only
//
// `--json` prints what the server answered instead of a table.

import { api, flags, resolveProject, table } from "./cli_client.ts";

/** How often `-f` and `--wait` look again. */
const FOLLOW_MS = 2_000;

type Task = {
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
};
type Machine = {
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

const ENDED = new Set(["done", "failed", "cancelled"]);

function ago(ms: number | null): string {
  if (ms === null) return "";
  const s = Math.max(0, (Date.now() - ms) / 1000);
  return s < 60 ? `${Math.round(s)} s ago` : s < 3600 ? `${Math.round(s / 60)} min ago` : s < 172_800 ? `${(s / 3600).toFixed(1)} h ago` : `${Math.round(s / 86_400)} days ago`;
}
const gb = (bytes: number) => (bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.round(bytes / 1e6)} MB`);
const pct = (fraction: number) => `${Math.round(fraction * 100)}%`;

/** Where a task is, in words: its machine, its chunks' machines, or why it waits. */
export function where(t: Task): string {
  if (t.chunks !== null && t.state === "running") return `${t.chunks.done}/${t.chunks.total} chunks on ${t.chunks.machines} machine${t.chunks.machines === 1 ? "" : "s"}`;
  if (t.state === "queued") return t.why ?? "waiting for a machine";
  if (t.state === "placed") return `next on ${t.machine ?? "?"}`;
  return t.machine ?? (t.pinned !== null ? `for ${t.pinned}` : "");
}

export function taskRows(tasks: Task[]): Record<string, unknown>[] {
  return tasks.map((t) => ({
    id: t.shortId,
    kind: t.kind,
    project: (t.projectName ?? t.projectId ?? "").slice(0, 32),
    what: t.what.slice(0, 40),
    state: t.state === "failed" && t.error ? `failed: ${t.error.slice(0, 40)}` : t.state,
    where: where(t).slice(0, 60),
    progress: t.state === "running" ? `${pct(t.progress)}${t.step ? ` ${t.step.slice(0, 30)}` : ""}` : t.state === "done" ? "100%" : "",
    when: ago(t.endedAt ?? t.startedAt ?? t.createdAt),
  }));
}

export function machineRows(machines: Machine[]): Record<string, unknown>[] {
  return machines.map((m) => {
    const room = m.headroom;
    return {
      machine: `${m.name}${m.mine ? "" : ` (${m.owner})`}`,
      state: m.status,
      load: room === null ? "" : `${room.load.toFixed(1)}/${m.cores} ${room.trend}`,
      idle: room === null ? "" : room.userActive ? "in use" : room.idleSeconds >= 60 ? `${Math.round(room.idleSeconds / 60)} min` : `${Math.round(room.idleSeconds)} s`,
      memory: room === null ? gb(m.memoryBytes) : `${gb(room.availableBytes)} free${room.memory === "ok" ? "" : ` (${room.memory})`}`,
      power: room?.power ?? "",
      encoders: m.encoders.join(","),
      footage: m.footage.totalBytes > 0 ? `${gb(m.footage.totalBytes)} · ${m.footage.projects.length}` : "",
      build: m.build,
      running: m.running.map((r) => `${r.kind} ${r.shortId} ${pct(r.progress)}`).join(", "),
      seen: m.status === "down" ? ago(m.lastSeen) : "",
    };
  });
}

function print(json: boolean, value: unknown, human: () => string): void {
  console.log(json ? JSON.stringify(value, null, 2) : human());
}

/** Follows a task to its end (ends when it's done, failed or cancelled); its outcome, and exit 1 unless done. */
async function follow(ref: string, json: boolean): Promise<void> {
  let said = "";
  let task: Task;
  for (;;) {
    task = await api<Task>("GET", `/api/farm/tasks/${encodeURIComponent(ref)}`);
    const line = `${task.shortId} ${task.state} ${where(task)}${task.state === "running" ? ` ${pct(task.progress)}${task.step ? ` ${task.step}` : ""}` : ""}`;
    if (!json && line !== said) console.error(line);
    said = line;
    if (ENDED.has(task.state)) break;
    await Bun.sleep(FOLLOW_MS);
  }
  if (json) console.log(JSON.stringify(task, null, 2));
  else if (task.state === "done") console.log(resultLine(task.result ?? null));
  else console.error(`edit: ${task.shortId} ${task.state}${task.error ? `: ${task.error}` : ""}`);
  if (task.state !== "done") process.exit(1);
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

async function create(kind: "export" | "review" | "agent", project: string, instruction: string | undefined, on: string | undefined, wait: boolean, json: boolean): Promise<void> {
  // A full id that isn't here is still sent (a prod project from a dev Edit, a cloud one not brought here yet).
  const id = await resolveProject(project).then(
    (found) => found.id,
    (error: unknown) => {
      if (/^p\d+-\d+$/.test(project)) return project;
      throw error;
    },
  );
  const made = await api<{ taskId: string; shortId: string; state: string; machine: string | null; why: string | null }>("POST", "/api/farm/tasks", { kind, project: id, ...(instruction === undefined ? {} : { instruction }), ...(on === undefined ? {} : { on }) });
  if (!wait || json) print(json && !wait, made, () => `${made.shortId}  ${made.state === "placed" ? `on ${made.machine}` : (made.why ?? made.state)}`);
  if (wait) await follow(made.taskId, json);
}

/** Runs one of the farm's `edit` commands (`args[0]` is its name). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  const words = given.rest;
  try {
    switch (command) {
      case "export": {
        if (words[0] === undefined) throw new Error("edit export <project> [--review] [--on <machine>] [--wait]");
        await create(given.has("review") ? "review" : "export", words[0], undefined, given.get("on"), given.has("wait"), given.json);
        return;
      }
      case "do": {
        if (words[0] === undefined || words.length < 2) throw new Error('edit do <project> "<instruction>" [--on <machine>] [--wait]');
        await create("agent", words[0], words.slice(1).join(" "), given.get("on"), given.has("wait"), given.json);
        return;
      }
      case "tasks": {
        const live = rest.includes("-f") || given.has("follow");
        const path = `/api/farm/tasks${given.has("all") ? "?all=1" : ""}`;
        // -f: ends with Ctrl-C.
        for (;;) {
          const tasks = await api<Task[]>("GET", path);
          const out = given.json ? JSON.stringify(tasks, null, 2) : tasks.length === 0 ? "No tasks." : table(taskRows(tasks), ["id", "kind", "project", "what", "state", "where", "progress", "when"]);
          if (live && process.stdout.isTTY) process.stdout.write("\x1b[2J\x1b[H");
          console.log(out);
          if (!live) return;
          await Bun.sleep(FOLLOW_MS);
        }
      }
      case "task": {
        const ref = words[0];
        const action = words[1];
        if (ref === undefined) throw new Error("edit task <id> [logs [-f]|cancel|retry|move <machine>]");
        const at = `/api/farm/tasks/${encodeURIComponent(ref)}`;
        if (action === undefined) {
          const task = await api<Task>("GET", at);
          print(given.json, task, () =>
            [
              `${task.shortId}  ${task.kind}  ${task.state}  ${where(task)}`,
              `${task.projectName ?? task.projectId ?? ""}: ${task.what}`,
              task.error ? `error: ${task.error}` : "",
              task.result ? `result: ${resultLine(task.result)}` : "",
              task.children && task.children.length > 0 ? `\n${table(taskRows(task.children), ["id", "what", "state", "where", "progress", "when"])}` : "",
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
        const machines = await api<Machine[]>("GET", "/api/farm/machines");
        print(given.json, machines, () => (machines.length === 0 ? "No machines yet: a signed-in, installed Edit joins by itself." : table(machineRows(machines), ["machine", "state", "load", "idle", "memory", "power", "encoders", "footage", "build", "running", "seen"])));
        return;
      }
      case "machine": {
        const [name, action, ...more] = words;
        if (name === undefined || action === undefined || !["kick", "unkick", "drain", "undrain", "rename"].includes(action)) throw new Error("edit machine <name> kick|unkick|drain|undrain|rename <new>");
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
