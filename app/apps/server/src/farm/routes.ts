// The farm's routes, for the `edit` command (cli_farm.ts) and the app's tasks
// list: making a task (here by default, on the farm only when asked: `createTask`), the queue, a task and its log,
// cancel, retry, move, the machines, and
// `edit on` (any edit command, or `sh …`, on another machine, sent through
// remote support's run channel: editSupport:requestRun, carried out there by
// remote_control.ts, its answer read back from where it put it). What acts on
// machines (kick, drain, rename, `on`) is for the command on this computer
// only, as `edit remote` is; the app only lists and cancels. Every call goes
// to prod's Convex as the person signed in here (convex.ts).

import * as fs from "node:fs";
import * as os from "node:os";

import type { App } from "../app.ts";
import * as cloud from "../cloud.ts";
import * as diag from "../diag.ts";
import { ApiError, bad, json } from "../http/errors.ts";
import { readJson, type RouteContext, type Router } from "../http/router.ts";
import * as machine from "../machine.ts";
import { join } from "../paths.ts";
import { requireLocalCli } from "../remote_support.ts";
import * as seams from "../seams.ts";
import { shortId } from "../short_id.ts";
import { BUILD } from "../version.ts";
import { type Backend, farm, support } from "./backend.ts";
import { cancelHere, linesHere, runHere, taskHere, tasksHere } from "./here.ts";
import { devEdit } from "./index.ts";
import { exportEstimates } from "./plan.ts";
import { turnArgs } from "./run.ts";
import { roomForTask } from "./disk.ts";
import { places, placeLine, type QueueMachine, type QueueTask } from "./queue.ts";

/** How long `edit on` waits for the other machine's answer by default, and at most. */
const ON_WAIT_S = 180;
const ON_WAIT_MAX_S = 3600;
/** How often `edit on` looks at whether it's been answered. */
const ON_POLL_MS = 2_000;
/** An agent turn's guess before any is measured. */
const TURN_S = 300;

/** Tests put in their own. */
export const backendFor = { make: (app: App): Backend => farm(app.store.home) };

const failed = (error: unknown) => (error instanceof ApiError ? error : bad(diag.messageOf(error)));

async function call<T>(work: () => Promise<T>): Promise<Response> {
  try {
    return json(await work());
  } catch (error) {
    throw failed(error);
  }
}

/** A task made: on the farm, or run on this machine (`here`: why, in words, "" when it's simply the default; here.ts). */
type Created = { taskId: string; shortId: string; state: string; machine: string | null; why: string | null; here?: string };

/** Why the farm can't take a task, from its error: its functions not in Convex yet, nobody signed in. Null: another failure. */
export function farmAbsent(error: unknown): string | null {
  const said = diag.messageOf(error);
  // Its functions not in the store, or a relay from before the farm went through it (machines_line.ts: "it needs deploying").
  if (/Could not find public function|it needs deploying/iu.test(said)) return "the farm isn't set up yet";
  if (/Sign in to Edit/iu.test(said)) return "nobody is signed in to the farm";
  return null;
}

/** Where a task is asked for: `on` a machine (named, trimmed), `anywhere`, and whether either sends it to the farm (`on` this machine doesn't). */
export function askedFor(app: App, given: { on?: unknown; anywhere?: unknown }): { on: string | undefined; anywhere: boolean; elsewhere: boolean; farmed: boolean } {
  const on = typeof given.on === "string" && given.on.trim() !== "" ? given.on.trim() : undefined;
  const anywhere = given.anywhere === true;
  if (anywhere && on !== undefined) throw bad("--on names one machine and --anywhere any free one: give one of them.");
  const elsewhere = on !== undefined && on !== machine.id() && on !== app.machine;
  return { on, anywhere, elsewhere, farmed: elsewhere || anywhere };
}

/**
 * A clean's request (clean_farm.ts `sendClean`, only ever to the farm): each footage with the options it's cleaned
 * with, and the chunks' length. Checked, or null when it isn't one.
 */
function cleanArgs(given: unknown): { items: { media: string; options: Record<string, unknown> }[]; chunkSeconds?: number } | null {
  if (typeof given !== "object" || given === null) return null;
  const { items, chunkSeconds } = given as { items?: unknown; chunkSeconds?: unknown };
  if (!Array.isArray(items) || items.length === 0 || items.length > 50) return null;
  const ok = items.every((one) => typeof one === "object" && one !== null && typeof (one as { media?: unknown }).media === "string" && typeof (one as { options?: unknown }).options === "object" && (one as { options?: unknown }).options !== null);
  if (!ok || (chunkSeconds !== undefined && (typeof chunkSeconds !== "number" || !(chunkSeconds > 0)))) return null;
  return { items: items as { media: string; options: Record<string, unknown> }[], ...(chunkSeconds === undefined ? {} : { chunkSeconds }) };
}

/**
 * A new task: an export, a review link or an agent turn. It runs on this machine (here.ts) unless it's asked for
 * elsewhere (Sphe, Dec 2: "having export automatically go to any free machine … by default it should be off and only
 * on as an option"): `on` another machine, or `anywhere` (any free machine, placed by Convex). Asked for elsewhere and
 * the farm isn't there (`farmAbsent`), it's refused, saying so, never run here instead. A dev Edit's projects and one
 * only on this machine never go (#36). A clean, frames, a clip and a thumbnail's turn only ever go to the farm:
 * here they run as their commands always have.
 */
export async function createTask(app: App, backend: Backend, given: { kind?: unknown; project?: unknown; instruction?: unknown; on?: unknown; anywhere?: unknown; options?: unknown; watermark?: unknown; model?: unknown; effort?: unknown; budget?: unknown; clean?: unknown; frames?: unknown; clip?: unknown; thumb?: unknown; into?: unknown }): Promise<Created> {
  const kind = given.kind;
  if (kind !== "export" && kind !== "review" && kind !== "agent" && kind !== "clean" && kind !== "frames" && kind !== "clip" && kind !== "thumb") throw bad("kind: export, review, agent, clean, frames, clip or thumb");
  if (kind === "thumb") return thumbTask(app, backend, given);
  if (typeof given.project !== "string" || !/^[a-zA-Z0-9_-]{1,120}$/u.test(given.project)) throw bad("Name the project.");
  const id = given.project;
  const { on, anywhere, elsewhere, farmed } = askedFor(app, given);
  const live = app.store.get(id);
  // A dev Edit's projects are dev's: they never go to the farm (prod), so they run here. A prod project named by id it may send.
  if (devEdit() && live !== null && farmed) throw bad("This is dev Edit: its projects never go to the farm, so they run only here (leave out --on and --anywhere).");
  if (devEdit() && live === null && !farmed) throw bad("That project isn't in this dev Edit: --anywhere (or --on <machine>) sends a prod project to the farm.");
  // A project only on this machine (not a cloud one) can run only here.
  const cloudOne = live === null || seams.cloudProjects.synced(app, id) !== null;
  if (!cloudOne && farmed) throw bad(`It's only on ${app.machine} (not in the cloud): it can run only here.`);
  let args: Record<string, unknown> = {};
  let what = kind === "export" ? "Export" : "Review link";
  let estimates = live === null ? { seconds: 0, memoryBytes: 2e9, footageBytes: 0 } : exportEstimates(live.project);
  if (kind === "agent") {
    const instruction = typeof given.instruction === "string" ? given.instruction.trim() : "";
    if (instruction === "") throw bad("Say what the agent should do.");
    if (instruction.length > 20_000) throw bad("An instruction is at most 20,000 characters.");
    // `edit do --model --effort --budget`: the turn's model and thinking level, and the US dollars it may spend (run.ts `turnArgs`).
    if (given.model !== undefined && (typeof given.model !== "string" || !/^[\w.:[\]-]{1,80}$/u.test(given.model))) throw bad("model: a model's name, as Claude Code takes it (opus, sonnet, claude-opus-5-5…)");
    if (given.effort !== undefined && typeof given.effort !== "string") throw bad("effort: low, medium, high, xhigh or max");
    if (given.budget !== undefined && (typeof given.budget !== "number" || !Number.isFinite(given.budget) || given.budget <= 0 || given.budget > 1000)) throw bad("budget: US dollars, more than 0 and at most 1000");
    // Against Claude Code's own list here, before the task is made (#47): an unknown name is refused now, with the names.
    const refused = await seams.agentPanel(app).checkTurn?.((given.model as string | undefined) ?? null, (given.effort as string | undefined) ?? null, live === null ? undefined : id);
    if (refused) throw bad(refused);
    args = { instruction, ...(given.model === undefined ? {} : { model: given.model }), ...(given.effort === undefined ? {} : { effort: given.effort }), ...(given.budget === undefined ? {} : { budget: given.budget }) };
    what = instruction.replace(/\s+/g, " ").slice(0, 300);
    estimates = { seconds: TURN_S, memoryBytes: 1e9, footageBytes: 0 };
  } else if (kind === "clean") {
    // Only to the farm: here, `edit clean` cleans as it always has (clean.ts), never through a task.
    if (!farmed) throw bad("A clean goes to the farm only with --on <another machine> or --anywhere.");
    const clean = cleanArgs(given.clean);
    if (clean === null || live === null) throw bad("Say which footage to clean, in a project on this machine.");
    args = clean;
    what = "Clean";
    estimates = (await import("../clean_farm.ts")).cleanEstimates(live.project, clean.items.map((one) => one.media));
  } else if (kind === "frames" || kind === "clip") {
    // Only to the farm: here, `edit frames` and `edit clip` draw and export through this machine's routes, never a task.
    if (!farmed) throw bad(`edit ${kind} goes to the farm only with --on <another machine> or --anywhere.`);
    const made = await import("../made_farm.ts");
    const asked = kind === "frames" ? made.framesArgs(given.frames) : made.clipArgs(given.clip);
    if (asked === null || live === null) throw bad(`Say which stretch of a project on this machine (${kind}: its frames${kind === "clip" ? " and its file's name" : ""}).`);
    args = { ...asked };
    what = `${kind === "frames" ? "Frames" : "Clip"} ${asked.start}–${asked.end}${kind === "frames" && (asked as { every: number }).every > 1 ? ` every ${(asked as { every: number }).every}` : ""}`;
    estimates = made.madeEstimates(live.project, kind, asked);
  } else {
    if (given.options !== undefined) {
      if (typeof given.options !== "object" || given.options === null || Array.isArray(given.options)) throw bad("options: an object");
      args = { options: given.options };
    }
    if (kind === "review" && typeof given.into === "string" && given.into.trim() !== "") args = { ...args, into: given.into.trim() };
  }
  // The watermark it carries ("" none); none named: the one its next share would carry (run.ts `markOf`).
  if (kind === "export" && typeof given.watermark === "string") args = { ...args, watermark: given.watermark };
  // Any free machine: an export may also be split over the free ones (run.ts `exportTask`); one sent to a named machine runs whole there.
  if (kind === "export" && anywhere) args = { ...args, anywhere: true };
  const here = (why: string): Created => {
    // A clean, frames or a clip never runs here as a task (refused above unless it's farmed).
    if (kind === "clean" || kind === "frames" || kind === "clip") throw bad(`${kind} goes to the farm only with --on <another machine> or --anywhere.`);
    const task = runHere(app, { kind, projectId: id, projectName: live?.project.name ?? null, what, args, why });
    return { taskId: task.taskId, shortId: task.shortId, state: task.state, machine: task.machine, why: null, here: why };
  };
  // Here unless asked for elsewhere: a cloud project not on this machine yet is brought here first (run.ts `bringHere`).
  // Room is decided before the task is accepted (#163): the cache is asked for what can be freed safely, and a task
  // that still can't fit is refused now with what would free it, never answered as running and failed a moment later.
  if (!farmed) {
    if ((kind === "export" || kind === "review") && live !== null) {
      const options = typeof args.options === "object" && args.options !== null ? (args.options as Record<string, unknown>) : {};
      const short = await roomForTask(app, live.project, kind === "review", options);
      if (short !== null) throw bad(`${short}. Edit's cache can't free enough: free space outside Edit, or send it with --on <machine> or --anywhere.`);
    }
    return here("");
  }
  return toFarm(backend, {
    kind,
    projectId: id,
    ...(live === null ? {} : { projectName: live.project.name.slice(0, 300) }),
    what,
    args: JSON.stringify(args),
    // A clean's chunks are sw-x264 (the one profile any machine makes alike), as a split export's are.
    ...(kind === "clean" ? { encoder: "sw-x264" } : {}),
    estimates,
  }, { on, elsewhere });
}

/**
 * `edit thumb --on/--anywhere`: a turn of a thumbnail's Claude on another machine where Claude is signed in (Convex
 * places a thumb only there). The thumbnail is the team's, in the cloud, so no project goes with it; a dev Edit's
 * thumbnails are dev's, so they never go (the farm is prod's).
 */
async function thumbTask(app: App, backend: Backend, given: { on?: unknown; anywhere?: unknown; thumb?: unknown }): Promise<Created> {
  const { on, elsewhere, farmed } = askedFor(app, given);
  if (!farmed) throw bad("A thumbnail's turn goes to the farm only with --on <another machine> or --anywhere.");
  if (devEdit()) throw bad("This is dev Edit: its thumbnails are dev's and never go to the farm (leave out --on and --anywhere).");
  const asked = (await import("../made_farm.ts")).thumbArgs(given.thumb);
  if (asked === null) throw bad("Say which thumbnail and what to tell its Claude.");
  return toFarm(backend, { kind: "thumb", what: asked.text.replace(/\s+/g, " ").slice(0, 300), args: JSON.stringify(asked), estimates: { seconds: TURN_S, memoryBytes: 1e9, footageBytes: 0 } }, { on, elsewhere });
}

/** A task made on the farm, pinned `on` a machine when asked; the farm not there, refused (never run here instead, unasked). */
async function toFarm(backend: Backend, row: Record<string, unknown>, asked: { on: string | undefined; elsewhere: boolean }): Promise<Created> {
  const { on, elsewhere } = asked;
  // A dev Edit's build isn't a prod one: its tasks run on whatever build the farm's machines are on.
  const build = devEdit() ? undefined : BUILD;
  // Ends when a short id isn't taken (a collision is one in millions: tried with a new id, three times at most).
  for (let tries = 1; ; tries++) {
    const taskId = crypto.randomUUID();
    try {
      return await backend.mutation<Created>("create", {
        taskId,
        shortId: shortId(taskId),
        ...row,
        ...(on === undefined ? {} : { pinned: on }),
        ...(build === undefined ? {} : { build }),
      });
    } catch (error) {
      // Asked for elsewhere and the farm isn't there: said, and nothing runs (never here instead, unasked).
      const absent = farmAbsent(error);
      if (absent !== null) throw bad(`${absent}, so it wasn't sent ${elsewhere ? `to ${on}` : "to another machine"}: leave out ${elsewhere ? "--on" : "--anywhere"} to run it on this one.`);
      if (tries >= 3 || !/short id taken/i.test(diag.messageOf(error))) throw error;
    }
  }
}

/**
 * A file a frames or clip task put up on another machine (made_farm.ts), by its key in the task's result: a link to
 * fetch it by and its size; 404 until it's there.
 */
async function madeInCloud(key: string): Promise<{ url: string; bytes: number }> {
  const { isMadeKey } = await import("../made_farm.ts");
  if (!isMadeKey(key)) throw bad("key: a file a farm task made");
  const there = await cloud.head(key).catch(() => null);
  if (there === null) throw new ApiError(404, `${key.slice(key.lastIndexOf("/") + 1)} isn't in the cloud yet`);
  return { url: await cloud.presign(key, "GET"), bytes: there.size };
}

type Machine = { machineId: string; name: string; supportDevice: string | null; status: string; build?: string; lastSeen?: number; owner?: string };
type Device = { deviceId: string; label: string; enabled: boolean; updatedAt: number; build?: string };

/** The remote-support device `name` names: a farm machine's, else a device's label (or a unique part of it). */
async function deviceFor(app: App, backend: Backend, name: string): Promise<{ device: string; label: string }> {
  const slug = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
  const wanted = slug(name);
  const machines = await backend.query<Machine[]>("machines", {});
  const pick = <T>(all: T[], label: (one: T) => string, id: (one: T) => string): T[] => {
    const exact = all.filter((one) => id(one) === name || slug(label(one)) === wanted);
    return exact.length > 0 ? exact : all.filter((one) => wanted !== "" && slug(label(one)).includes(wanted));
  };
  const seen = (ms: number | undefined) => {
    if (typeof ms !== "number" || ms <= 0) return "never seen";
    const seconds = Math.max(0, Math.round((Date.now() - ms) / 1000));
    if (seconds < 90) return "seen just now";
    if (seconds < 3600) return `seen ${Math.round(seconds / 60)}m ago`;
    if (seconds < 86_400) return `seen ${Math.round(seconds / 3600)}h ago`;
    return `seen ${Math.round(seconds / 86_400)}d ago`;
  };
  const machineWords = (m: Machine) => `${m.name} (id ${m.machineId.slice(0, 8)}, build ${m.build ?? "?"}, ${seen(m.lastSeen)})`;
  const deviceWords = (d: Device) => `${d.label} (id ${d.deviceId.slice(0, 8)}, build ${d.build ?? "?"}, ${seen(d.updatedAt)})`;
  const found = pick(machines.filter((m) => m.supportDevice !== null), (m) => m.name, (m) => m.machineId);
  if (found.length === 1) return { device: found[0]!.supportDevice!, label: found[0]!.name };
  if (found.length > 1) throw bad(`${name} could be:\n${found.map((m) => `  ${machineWords(m)}`).join("\n")}\nUse the machine's full id.`);
  const devices = (await support<Device[]>(app.store.home, "query", "devices", {})).filter((d) => d.enabled).sort((a, b) => b.updatedAt - a.updatedAt);
  const named = pick(devices, (d) => d.label, (d) => d.deviceId);
  const labels = [...new Set(named.map((d) => slug(d.label)))];
  if (named.length === 0) throw bad(`No machine is called ${name}: ${[...new Set([...machines.map((m) => m.name), ...devices.map((d) => d.label)])].join(", ")}`);
  if (labels.length > 1) throw bad(`${name} could be:\n${named.map((d) => `  ${deviceWords(d)}`).join("\n")}\nUse the device's full id.`);
  return { device: named[0]!.deviceId, label: named[0]!.label };
}

/**
 * `edit on <machine> <command…>`: the command run there (an edit command, or `sh …`), through remote support's run
 * channel; its output once it's answered. Waits `wait` seconds at most (ends when that machine answers or fails it).
 */
export async function onMachine(app: App, backend: Backend, given: { machine?: unknown; args?: unknown; wait?: unknown; seconds?: unknown }): Promise<{ machine: string; output: string; commandId: string; state: string }> {
  if (typeof given.machine !== "string" || given.machine.trim() === "") throw bad("Name the machine.");
  if (!Array.isArray(given.args) || given.args.length === 0 || !given.args.every((one) => typeof one === "string")) throw bad("Give the command to run there.");
  // `edit on studio edit tasks` is `edit on studio tasks`.
  const args = (given.args as string[])[0] === "edit" ? (given.args as string[]).slice(1) : (given.args as string[]);
  if (args.length === 0) throw bad("Give the command to run there.");
  const seconds = typeof given.seconds === "number" ? given.seconds : undefined;
  const wait = Math.min(ON_WAIT_MAX_S, Math.max(5, typeof given.wait === "number" ? given.wait : ON_WAIT_S));
  const { device, label } = await deviceFor(app, backend, given.machine.trim());
  const payload = args[0] === "sh" ? { do: "sh", command: args.slice(1).join(" "), ...(seconds === undefined ? {} : { seconds }) } : { do: "edit", args, ...(seconds === undefined ? {} : { seconds }) };
  const commandId = crypto.randomUUID();
  await support(app.store.home, "mutation", "requestRun", { deviceId: device, commandId, payload: JSON.stringify(payload), minutes: Math.max(1, Math.ceil(wait / 60)) });
  const began = Date.now();
  // Ends when that machine has answered (complete or failed), or `wait` has gone by.
  for (;;) {
    await Bun.sleep(ON_POLL_MS);
    const history = await support<{ commandId: string; state: string; detail?: string }[]>(app.store.home, "query", "history", { deviceId: device });
    const ours = history.find((one) => one.commandId === commandId);
    if (ours?.state === "failed") throw bad(`${label}: ${ours.detail ?? "it failed"}`);
    if (ours?.state === "complete") return { machine: label, output: await answerOf(ours.detail ?? ""), commandId, state: "complete" };
    if (Date.now() - began > wait * 1000) {
      return { machine: label, output: `${label} ${ours?.state === "claimed" ? "is still running it" : "hasn't taken it yet (is Edit running there?)"} after ${wait} s. It waits there for ${Math.ceil(wait / 60)} min.`, commandId, state: ours?.state ?? "pending" };
    }
  }
}

/** The answer a run put up beside the problem reports ("Sent: edit/reports/…"), else what it said. */
async function answerOf(detail: string): Promise<string> {
  const key = /edit\/reports\/[^\s]+\.txt/.exec(detail)?.[0];
  if (key === undefined) return detail;
  const dir = fs.mkdtempSync(join(os.tmpdir(), "edit-on-"));
  const local = join(dir, "answer.txt");
  try {
    await cloud.download(key, local);
    const text = fs.readFileSync(local, "utf8");
    // The answer's own header (asked, machine, build, when) goes; a clean exit's output is shown as it came.
    const body = text.replace(/^Asked:[\s\S]*?\n\n/, "");
    return /^exit 0\n\nstdout:\n/.test(body) && !body.includes("\n\nstderr:\n") ? body.replace(/^exit 0\n\nstdout:\n/, "") : body;
  } catch (error) {
    return `${detail} (it couldn't be fetched from here: ${diag.messageOf(error)})`;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * The queue with each waiting or running task's place in its machine's line (queue.ts): `place` ("2nd on kenobi,
 * after l6ihm · starts ~12 min") and its numbers (`placed`). The machines are read beside it; unread, it's the queue alone.
 */
export async function withPlaces(backend: Backend, args: Record<string, unknown>): Promise<unknown[]> {
  const [tasks, machines] = await Promise.all([backend.query<(QueueTask & Record<string, unknown>)[]>("tasks", args), backend.query<QueueMachine[]>("machines", {}).catch(() => [] as QueueMachine[])]);
  const placed = places(tasks, machines);
  return tasks.map((t) => {
    const at = placed.get(t.shortId);
    return at === undefined ? t : { ...t, place: placeLine(t, at), placed: at };
  });
}

/**
 * The farm's queue with the tasks run here (here.ts) before it: those still running, every one of the last hour with
 * `all`; the whole cut to `limit`. The farm not there, the ones here alone (when there are any).
 */
export async function tasksWithHere(backend: Backend, all: boolean, limit?: number): Promise<unknown[]> {
  const here = tasksHere().filter((task) => all || task.state === "running");
  const cut = (tasks: unknown[]) => (limit !== undefined && Number.isFinite(limit) && limit >= 0 ? tasks.slice(0, limit) : tasks);
  try {
    return cut([...here, ...(await withPlaces(backend, { all, ...(limit === undefined ? {} : { limit }) }))]);
  } catch (error) {
    if (here.length > 0 && farmAbsent(error) !== null) return cut(here);
    throw error;
  }
}

/**
 * An agent task with its turn's model, effort, budget and spend (`turn`; #47): what it was asked to run on (its
 * arguments), what it ran on and spent once done (its result), and while it runs here, the turn itself as it goes.
 */
export function withTurn(app: App, task: unknown): unknown {
  const one = task as { kind?: unknown; state?: unknown; projectId?: unknown; machine?: unknown; here?: unknown; startedAt?: unknown; args?: unknown; result?: unknown } | null;
  if (one === null || typeof one !== "object" || one.kind !== "agent") return task;
  const read = (text: unknown): Record<string, unknown> => {
    try {
      const value: unknown = typeof text === "string" ? JSON.parse(text) : null;
      return value !== null && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
    } catch {
      return {};
    }
  };
  const asked = turnArgs(read(one.args));
  const ended = read(one.result);
  const here = one.here === true || one.machine === app.machine;
  const live = here && one.state === "running" && typeof one.projectId === "string" ? (seams.agentPanel(app).turnUse?.(one.projectId) ?? null) : null;
  const current = live !== null && (typeof one.startedAt !== "number" || live.started >= one.startedAt - 60_000) ? live : null;
  const turn = {
    model: current?.model ?? (typeof ended.model === "string" ? ended.model : (asked.model ?? null)),
    effort: current?.effort ?? (typeof ended.effort === "string" ? ended.effort : (asked.effort ?? null)),
    budget_usd: current?.budget_usd ?? (typeof ended.budget_usd === "number" ? ended.budget_usd : (asked.budget ?? null)),
    spent_usd: current?.spent_usd ?? (typeof ended.spent_usd === "number" ? ended.spent_usd : null),
  };
  return { ...one, turn };
}

const id = (context: RouteContext<App>) => {
  const given = context.params.id ?? "";
  if (!/^[a-zA-Z0-9_-]{3,120}$/u.test(given)) throw bad("Give a task's id or short id.");
  return given;
};

export function routes(router: Router<App>): void {
  const b = (context: RouteContext<App>) => backendFor.make(context.app);
  router.get("/api/farm/tasks", (context) => call(async () => (await tasksWithHere(b(context), context.query.get("all") === "1", context.query.has("limit") ? Number(context.query.get("limit")) : undefined)).map((task) => withTurn(context.app, task))));
  router.post("/api/farm/tasks", async (context) => {
    const given = await readJson<Record<string, unknown>>(context);
    return call(() => createTask(context.app, b(context), given ?? {}));
  });
  router.get("/api/farm/tasks/{id}", (context) => call(async () => withTurn(context.app, taskHere(id(context)) ?? (await b(context).query("task", { task: id(context) })))));
  router.get("/api/farm/tasks/{id}/logs", (context) => call(async () => linesHere(id(context), Number(context.query.get("after") ?? 0) || 0) ?? b(context).query("logs", { task: id(context), after: Number(context.query.get("after") ?? 0) || 0 })));
  router.post("/api/farm/tasks/{id}/cancel", (context) => call(async () => cancelHere(id(context)) ?? b(context).mutation("cancel", { task: id(context) })));
  router.post("/api/farm/tasks/{id}/retry", (context) => call(() => b(context).mutation("retry", { task: id(context) })));
  router.post("/api/farm/tasks/{id}/move", async (context) => {
    requireLocalCli(context);
    const given = await readJson<{ machine?: unknown }>(context);
    if (typeof given?.machine !== "string" || given.machine.trim() === "") throw bad("Name the machine.");
    return call(() => b(context).mutation("move", { task: id(context), machine: given.machine as string }));
  });
  router.get("/api/farm/made", (context) => call(() => madeInCloud(context.query.get("key") ?? "")));
  router.get("/api/farm/machines", (context) => call(() => b(context).query("machines", {})));
  router.post("/api/farm/machines/{name}/{action}", async (context) => {
    requireLocalCli(context);
    const action = context.params.action ?? "";
    if (!["kick", "unkick", "drain", "undrain", "rename"].includes(action)) throw bad("kick, unkick, drain, undrain or rename");
    const given = action === "rename" ? await readJson<{ name?: unknown }>(context) : null;
    return call(() => b(context).mutation("machine", { machine: decodeURIComponent(context.params.name ?? ""), action, ...(typeof given?.name === "string" ? { name: given.name } : {}) }));
  });
  router.post("/api/farm/on", async (context) => {
    requireLocalCli(context);
    const given = await readJson<Record<string, unknown>>(context);
    return call(() => onMachine(context.app, b(context), given ?? {}));
  });
}
