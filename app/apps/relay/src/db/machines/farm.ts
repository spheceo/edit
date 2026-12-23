import type { Doc } from "./docs";
import { changesProject, dormant, down, fetchSeconds, ineligible, lanes, LEASE_MS, MAX_ATTEMPTS, needsOf, place, renders, slotsOf, WAKE_S, workSeconds, type Kind, type MachineView, type TaskView } from "./farm-place";
import { Deferred, person, Refusal, validId, type MachinePort, type MachinesCtx, type Who } from "./kit";
import { v } from "./values";

/**
 * Edit's farm in the Machines object (D1_REWRITE.md, step 3, `Machines`): every function of accounts'
 * convex/editFarm.ts, line for line, on the object's SQLite (docs.ts), so claim with its cross-owner `projectBusy`,
 * split, the cascade of an end, an owner's change requeuing the last owner's work, the short ids unique across the
 * farm, leases and their expiry are each one single-threaded transaction, as they were in Convex. Placement is
 * editFarmPlace.ts itself (farm-place.ts). The comments on each function are Convex's; what differs is said.
 *
 * - `machine`'s kick and unkick write the denial record in D1 (accountKicked, with the machine's Edit sign-ins ended
 *   and audited, as accounts.ts `kickMachine`/`letMachineBack` did in the same Convex mutation) between the checks
 *   and the object's own effects (`Deferred`, store.ts), each part durable and finished by the alarm if cut short.
 * - `sweep` is the object's alarm (store.ts), not a cron.
 */

type Task = Doc;
type Machine = Doc;
type Ctx = MachinesCtx;

export const KICKED = "An admin removed this machine from the farm.";
/** Ended tasks (and their logs) are kept this long. */
export const KEEP_MS = 30 * 86_400_000;
const ENDED = new Set(["done", "failed", "cancelled"]);
const ended = (t: Task) => ENDED.has(t.state as string);
const isAdmin = (who: Who) => who.admin === true;
const nameOf = (who: Who) => (typeof who.name === "string" && who.name !== "" ? who.name.slice(0, 120) : undefined);
const shown = (m: Machine) => (m.name as string | undefined) ?? (m.label as string);
const slug = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");

const MACHINES = "editMachines";
const TASKS = "editTasks";
const LOGS = "editTaskLogs";

type Headroom = { power?: "mains" | "battery" | "unknown"; small?: boolean; heavy?: boolean; why?: string };
type Speeds = { exportSpv?: number; chunkSpv?: number; downloadBps?: number };

function view(m: Machine): MachineView {
  const headroom = m.headroom as Headroom | undefined;
  const speeds = m.speeds as Speeds;
  return {
    machineId: m.machineId as string,
    owner: m.owner as string,
    label: shown(m),
    kind: m.kind as MachineView["kind"],
    env: m.env as MachineView["env"],
    build: m.build as string,
    status: m.status as MachineView["status"],
    lastSeen: m.lastSeen as number,
    encoders: m.encoders as string[],
    claude: m.claude as boolean,
    cores: m.cores as number,
    ...(m.slots === undefined ? {} : { slots: m.slots as number }),
    power: headroom?.power ?? "unknown",
    small: headroom?.small ?? false,
    heavy: headroom?.heavy ?? false,
    ...(speeds.exportSpv === undefined ? {} : { exportSpv: speeds.exportSpv }),
    ...(speeds.chunkSpv === undefined ? {} : { chunkSpv: speeds.chunkSpv }),
    ...(speeds.downloadBps === undefined ? {} : { downloadBps: speeds.downloadBps }),
    footage: Object.fromEntries((m.footage as { projects: { id: string; bytes: number }[] }).projects.map((p) => [p.id, p.bytes])),
    // Edit's heartbeat says heavy work waits for the disk in its why (server farm/index.ts `mayHeavy`).
    ...(headroom?.heavy === false && headroom.why?.startsWith("waiting for the disk") === true ? { diskShort: headroom.why } : {}),
  };
}

function taskView(t: Task): TaskView {
  return {
    taskId: t.taskId as string,
    owner: t.owner as string,
    kind: t.kind as Kind,
    state: t.state as string,
    tried: t.tried as string[],
    estimates: t.estimates as TaskView["estimates"],
    createdAt: t.createdAt as number,
    ...(t.projectId === undefined ? {} : { projectId: t.projectId as string }),
    ...(t.build === undefined ? {} : { build: t.build as string }),
    ...(t.encoder === undefined ? {} : { encoder: t.encoder as string }),
    ...(t.pinned === undefined ? {} : { pinned: t.pinned as string }),
    ...(t.machine === undefined ? {} : { machine: t.machine as string }),
    ...(t.progress === undefined ? {} : { progress: t.progress as number }),
    ...(t.split === undefined ? {} : { split: t.split as boolean }),
  };
}

const machineRow = (ctx: Ctx, machineId: string) => ctx.db.unique(MACHINES, "by_machine", [machineId]);
const taskRow = (ctx: Ctx, taskId: string) => ctx.db.unique(TASKS, "by_task", [taskId]);
const ownerTasks = (ctx: Ctx, owner: string, state: string) => ctx.db.index(TASKS, "by_owner_state", { eq: [owner, state], take: 500 });
const machineTasks = (ctx: Ctx, machineId: string, state: string) => ctx.db.index(TASKS, "by_machine_state", { eq: [machineId, state], take: 200 });

/** The caller's own machine, for what only it does (heartbeat, claim, report); a kicked one is refused. */
function ownMachine(ctx: Ctx, who: Who, machineId: string): Machine {
  const m = machineRow(ctx, machineId);
  if (!m || m.owner !== who.subject) throw new Refusal("This machine isn't yours.");
  if (m.status === "kicked") throw new Refusal(KICKED);
  return m;
}

/** The machines `who` sees: their own, or everyone's for an admin. */
function visibleMachines(ctx: Ctx, who: Who): Machine[] {
  if (isAdmin(who)) return ctx.db.all(MACHINES, 500);
  return ctx.db.index(MACHINES, "by_owner", { eq: [who.subject], take: 200 });
}

/** When a machine was last seen, in a word; stable enough for an error a person can compare with `edit machines`. */
function seenWord(ms: unknown, now: number): string {
  if (typeof ms !== "number" || ms <= 0) return "never seen";
  const seconds = Math.max(0, Math.round((now - ms) / 1000));
  if (seconds < 90) return "seen just now";
  if (seconds < 3600) return `seen ${Math.round(seconds / 60)}m ago`;
  if (seconds < 86_400) return `seen ${Math.round(seconds / 3600)}h ago`;
  return `seen ${Math.round(seconds / 86_400)}d ago`;
}

/** A machine in an error with what tells same-named ones apart: short id, owner, build and when it last answered. */
function machineWords(m: Machine, now: number): string {
  const id = String(m.machineId ?? "");
  const owner = typeof m.ownerName === "string" && m.ownerName !== "" ? m.ownerName : String(m.owner ?? "");
  return `${shown(m)} (id ${id.slice(0, 8)}, ${owner}, build ${String(m.build ?? "?")}, ${seenWord(m.lastSeen, now)})`;
}

/** Every machine whose id or name matches `ref`, exact matches before parts of a name. */
function machineMatches(machines: Machine[], ref: string): Machine[] {
  const wanted = slug(ref);
  const exact = machines.filter((m) => m.machineId === ref || slug(shown(m)) === wanted || slug(m.label as string) === wanted);
  return exact.length > 0 ? exact : machines.filter((m) => wanted !== "" && (slug(shown(m)).includes(wanted) || (m.machineId as string).startsWith(ref)));
}

/** A machine by its id, its name, or a part of its name that names one alone. */
function findMachine(ctx: Ctx, who: Who, ref: string, ownOnly: boolean): Machine {
  const visible = visibleMachines(ctx, who);
  const all = visible.filter((m) => !ownOnly || m.owner === who.subject);
  const found = machineMatches(all, ref);
  if (found.length === 1) return found[0]!;
  const now = ctx.now();
  if (found.length === 0) {
    if (ownOnly) {
      // A non-admin's ordinary list is their own machines; for this error alone the farm checks every machine
      // for the name they gave, so a teammate's idle machine is named for what it is instead of "none of yours" (#167).
      const everyone = isAdmin(who) ? visible : ctx.db.all(MACHINES, 500);
      const teammates = machineMatches(everyone.filter((m) => m.owner !== who.subject), ref);
      if (teammates.length > 0) {
        const one = teammates[0]!;
        throw new Refusal(`${ref} is ${machineWords(one, now)}, a teammate's machine. Only its owner can pin work to it; use --anywhere, or ask its owner to send the work there.`);
      }
    }
    throw new Refusal(`No machine${ownOnly ? " of yours" : ""} is called ${ref}${all.length > 0 ? `: ${all.map((m) => machineWords(m, now)).join("; ")}` : ""}.`);
  }
  throw new Refusal(`${ref} could be:\n${found.map((m) => `  ${machineWords(m, now)}`).join("\n")}\nUse the machine's id after --on (the first letters are enough when they name one).`);
}

/** A task by its id, its short id, or a prefix of 3+ of that; a chunk's export for what acts on the whole. */
function findTask(ctx: Ctx, who: Who, ref: string): Task {
  const whole = taskRow(ctx, ref);
  if (whole && mayFind(who)(whole)) return whole;
  const prefix = ref.toLowerCase();
  if (prefix.length >= 3 && /^[a-z2-7]+$/.test(prefix)) {
    const found = ctx.db.index(TASKS, "by_short", { range: { gte: prefix, lt: `${prefix}~` }, take: 50 }).filter(mayFind(who));
    if (found.length === 1) return found[0]!;
    if (found.length > 1) throw new Refusal(`${ref} could be ${found.map((t) => t.shortId).join(", ")}.`);
  }
  throw new Refusal(`No task ${ref}.`);
}
const mayFind = (who: Who) => (t: Task) => t.owner === who.subject || isAdmin(who);

function rootOf(ctx: Ctx, t: Task): Task {
  if (t.parent === undefined) return t;
  return taskRow(ctx, t.parent as string) ?? t;
}

function dropRunning(ctx: Ctx, machineId: string | undefined, taskId: string) {
  if (machineId === undefined) return;
  const m = machineRow(ctx, machineId);
  const running = m?.running as string[] | undefined;
  if (m && running!.includes(taskId)) ctx.db.patch(MACHINES, m._id, { running: running!.filter((one) => one !== taskId) });
}

/** Ends `t` (and, for a chunk that failed, its export; for an export, its chunks still going). */
function end(ctx: Ctx, t: Task, state: "done" | "failed" | "cancelled", extra: Record<string, unknown>, now: number): void {
  ctx.db.patch(TASKS, t._id, { state, endedAt: now, updatedAt: now, leaseUntil: undefined, why: undefined, ...extra });
  dropRunning(ctx, t.machine as string | undefined, t.taskId as string);
  if (t.parent !== undefined && state === "failed") {
    const parent = taskRow(ctx, t.parent as string);
    if (parent && !ended(parent)) end(ctx, parent, "failed", { error: `A chunk failed: ${(extra.error as string | undefined) ?? "no reason given"}`.slice(0, 2000) }, now);
  }
  if (t.split === true || t.kind === "export") {
    const children = ctx.db.index(TASKS, "by_parent", { eq: [t.taskId], take: 1000 });
    for (const child of children) if (!ended(child)) end(ctx, child, "cancelled", {}, now);
  }
}

/** One failed attempt on `machineId`: tried again elsewhere, or stopped after the third (or when it can't be). */
function failAttempt(ctx: Ctx, t: Task, machineId: string | undefined, error: string, now: number, retry = true): void {
  const attempts = (t.attempts as number) + 1;
  const tried = t.tried as string[];
  const after = machineId !== undefined && !tried.includes(machineId) ? [...tried, machineId] : tried;
  const said = error.slice(0, 2000);
  if (!retry || attempts >= MAX_ATTEMPTS) {
    end(ctx, t, "failed", { attempts, tried: after, error: retry ? `Failed ${attempts} times. The last: ${said}` : said }, now);
    return;
  }
  dropRunning(ctx, t.machine as string | undefined, t.taskId as string);
  ctx.db.patch(TASKS, t._id, { state: "queued", machine: undefined, leaseUntil: undefined, attempts, tried: after, error: said, why: undefined, step: undefined, updatedAt: now });
}

/** Back to the queue without counting an attempt (the person came back, a lock is held, a machine was kicked or moved). */
function requeue(ctx: Ctx, t: Task, why: string | undefined, now: number): void {
  dropRunning(ctx, t.machine as string | undefined, t.taskId as string);
  ctx.db.patch(TASKS, t._id, { state: "queued", machine: undefined, leaseUntil: undefined, why, step: undefined, updatedAt: now });
}

/** Places every waiting task of `owner` again (editFarmPlace.ts). */
function placeOwner(ctx: Ctx, owner: string, now: number): void {
  const waiting = [...ownerTasks(ctx, owner, "queued"), ...ownerTasks(ctx, owner, "placed")];
  if (waiting.length === 0) return;
  const machines = ctx.db.index(MACHINES, "by_owner", { eq: [owner], take: 200 });
  const running = ownerTasks(ctx, owner, "running");
  const plan = place(machines.map(view), waiting.map(taskView), running.map(taskView), now);
  for (const t of waiting) {
    const p = plan.get(t.taskId as string);
    if (p === undefined) continue;
    const state = p.machine === null ? "queued" : "placed";
    const machine = p.machine ?? undefined;
    if (t.state !== state || t.machine !== machine || t.why !== p.why) ctx.db.patch(TASKS, t._id, { state, machine, why: p.why, updatedAt: now });
  }
}

/** Running tasks of `owner` whose lease ran out go back to the queue (an attempt each). */
function expireOwner(ctx: Ctx, owner: string, now: number): void {
  for (const t of ownerTasks(ctx, owner, "running")) {
    if (t.leaseUntil !== undefined && (t.leaseUntil as number) < now) expire(ctx, t, now);
  }
}
function expire(ctx: Ctx, t: Task, now: number): void {
  const m = t.machine === undefined ? null : machineRow(ctx, t.machine as string);
  failAttempt(ctx, t, t.machine as string | undefined, `${m ? shown(m) : "Its machine"} stopped answering (asleep, closed or offline).`, now);
}

// ---------------------------------------------------------------- validators (editFarmSchema.ts)

const headroomFields = v.object({
  // How long since the person touched their computer: Edits from before Dec 23 send it. Dropped (`headroomOf`).
  idleSeconds: v.optional(v.number()),
  userActive: v.optional(v.boolean()),
  load: v.number(),
  trend: v.string(),
  availableBytes: v.number(),
  totalBytes: v.number(),
  memory: v.string(),
  power: v.union(v.literal("mains"), v.literal("battery"), v.literal("unknown")),
  small: v.boolean(),
  heavy: v.boolean(),
  why: v.optional(v.string()),
});
/** What's kept and told of a machine's headroom: never when its person last used it, which older Edits send. */
function headroomOf(given: Record<string, unknown>): Record<string, unknown> {
  const { idleSeconds: _idle, userActive: _active, ...kept } = given;
  return typeof kept.why === "string" ? { ...kept, why: plainWhy(kept.why) } : kept;
}
/** Older Edits said for how long: "in use (idle 3 of 15 minutes)". */
const plainWhy = (why: string): string => why.replace(/\bin use \(idle[^)]*\)/, "Edit is in use");
const speedFields = v.object({ exportSpv: v.optional(v.number()), chunkSpv: v.optional(v.number()), downloadBps: v.optional(v.number()) });
const footageFields = v.object({ totalBytes: v.number(), projects: v.array(v.object({ id: v.string(), bytes: v.number(), complete: v.boolean() })) });
const estimateFields = v.object({ seconds: v.number(), memoryBytes: v.number(), footageBytes: v.number() });

// ---------------------------------------------------------------- a machine's own calls

const heartbeat: MachinePort = {
  kind: "mutation",
  args: {
    machineId: v.string(),
    label: v.string(),
    env: v.union(v.literal("prod"), v.literal("dev")),
    build: v.string(),
    platform: v.string(),
    cores: v.number(),
    memoryBytes: v.number(),
    slots: v.optional(v.number()),
    gpu: v.optional(v.string()),
    encoders: v.array(v.string()),
    kind: v.union(v.literal("own"), v.literal("boat")),
    claude: v.boolean(),
    supportDevice: v.optional(v.string()),
    headroom: headroomFields,
    speeds: speedFields,
    footage: footageFields,
  },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; label: string; build: string; platform: string; gpu?: string; supportDevice?: string; slots?: number; kind: string; claude: boolean; encoders: string[]; footage: { totalBytes: number; projects: { id: string; bytes: number; complete: boolean }[] } };
    validId(a.machineId);
    if (a.supportDevice !== undefined) validId(a.supportDevice);
    if (!a.label.trim() || a.label.length > 120 || a.build.length > 120 || a.platform.length > 40 || (a.gpu?.length ?? 0) > 200) throw new Refusal("Invalid machine details.");
    const now = ctx.now();
    const old = machineRow(ctx, a.machineId);
    if (old?.status === "kicked") throw new Refusal(KICKED);
    const ownerName = nameOf(who);
    const data = {
      ...args,
      headroom: headroomOf(args.headroom as Record<string, unknown>),
      owner: who.subject,
      ...(ownerName === undefined ? {} : { ownerName }),
      encoders: a.encoders.slice(0, 8).map((one) => one.slice(0, 40)),
      claude: a.kind === "boat" ? false : a.claude,
      // Only a boat cluster runs more than one render at once; a machine that stops saying so is one again.
      slots: a.kind === "boat" && a.slots !== undefined ? slotsOf({ slots: a.slots }) : undefined,
      lastSeen: now,
      footage: { totalBytes: a.footage.totalBytes, projects: a.footage.projects.slice(0, 300).map((p) => ({ ...p, id: p.id.slice(0, 120) })) },
    };
    let status = "up";
    let name: string | undefined;
    if (old) {
      if (old.owner !== who.subject) {
        // Someone else signed in on it: theirs from now, and what it held of the last person's goes back to the queue.
        for (const id of old.running as string[]) {
          const t = taskRow(ctx, id);
          if (t && t.state === "running") requeue(ctx, t, undefined, now);
        }
        ctx.db.patch(MACHINES, old._id, { ...data, name: undefined, status: "up", running: [] });
        placeOwner(ctx, old.owner as string, now);
      } else {
        ctx.db.patch(MACHINES, old._id, data);
        status = old.status as string;
        name = old.name as string | undefined;
      }
    } else ctx.db.insert(MACHINES, { ...data, status: "up", running: [] });
    expireOwner(ctx, who.subject, now);
    placeOwner(ctx, who.subject, now);
    return { status, name: name ?? a.label };
  },
};

/** The next task placed on this machine that it may start now, taken in one transaction (or null). */
const claim: MachinePort = {
  kind: "mutation",
  args: { machineId: v.string(), small: v.boolean(), heavy: v.boolean() },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; small: boolean; heavy: boolean };
    const m = ownMachine(ctx, who, a.machineId);
    const now = ctx.now();
    const headroom = m.headroom as Record<string, unknown> | undefined;
    ctx.db.patch(MACHINES, m._id, { lastSeen: now, ...(headroom ? { headroom: { ...headroomOf(headroom), small: a.small, heavy: a.heavy } } : {}) });
    if (m.status !== "up" || m.env !== "prod") return null;
    const running = machineTasks(ctx, a.machineId, "running");
    // Renders at once: one, or a boat cluster's slots.
    const full = running.filter((t) => renders(t.kind as Kind) && t.split !== true).length >= slotsOf(m as { slots?: number });
    const placed = machineTasks(ctx, a.machineId, "placed").sort((x, y) => (x.createdAt as number) - (y.createdAt as number));
    for (const t of placed) {
      if (renders(t.kind as Kind) && full) continue;
      if (t.needs === "heavy" ? !a.heavy : !a.small) continue;
      if (changesProject(t.kind as Kind) && t.projectId !== undefined && projectBusy(ctx, t)) continue;
      const leaseUntil = now + LEASE_MS;
      ctx.db.patch(TASKS, t._id, { state: "running", leaseUntil, startedAt: (t.startedAt as number | undefined) ?? now, why: undefined, progress: undefined, step: undefined, updatedAt: now });
      ctx.db.patch(MACHINES, m._id, { running: [...(m.running as string[]).filter((one) => one !== t.taskId), t.taskId] });
      return { ...t, state: "running", leaseUntil };
    }
    return null;
  },
};

/** A change to `t`'s project runs or waits ahead of it: one at a time per project, oldest first (across every owner). */
function projectBusy(ctx: Ctx, t: Task): boolean {
  for (const state of ["running", "placed", "queued"] as const) {
    const others = ctx.db.index(TASKS, "by_project_state", { eq: [t.projectId, state], take: 100 });
    if (others.some((o) => o.taskId !== t.taskId && changesProject(o.kind as Kind) && (state === "running" || (o.createdAt as number) < (t.createdAt as number) || (o.createdAt === t.createdAt && o._creationTime < t._creationTime)))) return true;
  }
  return false;
}

/** The lease renewed, with how far it is; `ok: false` when it's no longer this machine's to run (cancelled, moved, expired). */
const renew: MachinePort = {
  kind: "mutation",
  args: { machineId: v.string(), taskId: v.string(), progress: v.optional(v.number()), step: v.optional(v.string()) },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; taskId: string; progress?: number; step?: string };
    const m = ownMachine(ctx, who, a.machineId);
    const t = taskRow(ctx, a.taskId);
    const now = ctx.now();
    ctx.db.patch(MACHINES, m._id, { lastSeen: now });
    if (!t || t.machine !== a.machineId || t.state !== "running") return { ok: false, state: t?.state ?? "gone" };
    ctx.db.patch(TASKS, t._id, {
      leaseUntil: now + LEASE_MS,
      updatedAt: now,
      ...(a.progress === undefined ? {} : { progress: Math.min(1, Math.max(0, a.progress)) }),
      ...(a.step === undefined ? {} : { step: a.step.slice(0, 200) }),
    });
    return { ok: true, state: t.state };
  },
};

/** How it went: done with its result, or failed (tried again elsewhere unless `retry` is false or it's the third time). */
const finish: MachinePort = {
  kind: "mutation",
  args: { machineId: v.string(), taskId: v.string(), ok: v.boolean(), result: v.optional(v.string()), error: v.optional(v.string()), retry: v.optional(v.boolean()) },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; taskId: string; ok: boolean; result?: string; error?: string; retry?: boolean };
    ownMachine(ctx, who, a.machineId);
    const t = taskRow(ctx, a.taskId);
    if (!t || t.machine !== a.machineId || t.state !== "running") return { ok: false };
    const now = ctx.now();
    if (a.ok) end(ctx, t, "done", { progress: 1, step: undefined, error: undefined, ...(a.result === undefined ? {} : { result: a.result.slice(0, 16_000) }) }, now);
    else failAttempt(ctx, t, a.machineId, a.error ?? "It failed without saying why.", now, a.retry ?? true);
    placeOwner(ctx, t.owner as string, now);
    return { ok: true };
  },
};

/** Given back without counting an attempt: the person came back to the machine, or its project's lock is held. */
const release: MachinePort = {
  kind: "mutation",
  args: { machineId: v.string(), taskId: v.string(), why: v.string(), small: v.boolean(), heavy: v.boolean() },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; taskId: string; why: string; small: boolean; heavy: boolean };
    const m = ownMachine(ctx, who, a.machineId);
    const t = taskRow(ctx, a.taskId);
    if (!t || t.machine !== a.machineId || t.state !== "running") return { ok: false };
    const now = ctx.now();
    const headroom = m.headroom as Record<string, unknown> | undefined;
    if (headroom) ctx.db.patch(MACHINES, m._id, { headroom: { ...headroomOf(headroom), small: a.small, heavy: a.heavy } });
    requeue(ctx, t, plainWhy(a.why).slice(0, 300), now);
    placeOwner(ctx, t.owner as string, now);
    return { ok: true };
  },
};

/** Lines for a task's log, from the machine running it. */
const log: MachinePort = {
  kind: "mutation",
  args: { machineId: v.string(), taskId: v.string(), lines: v.array(v.object({ at: v.number(), line: v.string() })) },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; taskId: string; lines: { at: number; line: string }[] };
    const m = ownMachine(ctx, who, a.machineId);
    const t = taskRow(ctx, a.taskId);
    if (!t || t.machine !== a.machineId) return { ok: false };
    for (const one of a.lines.slice(0, 100)) ctx.db.insert(LOGS, { taskId: t.taskId, at: one.at, machine: shown(m), line: one.line.slice(0, 2000) });
    return { ok: true };
  },
};

/** An export splits into chunk tasks (one per content key; a key already queued or done is kept, not made again). */
const split: MachinePort = {
  kind: "mutation",
  args: {
    machineId: v.string(),
    taskId: v.string(),
    encoder: v.string(),
    build: v.optional(v.string()),
    chunks: v.array(v.object({ taskId: v.string(), shortId: v.string(), chunkKey: v.string(), what: v.string(), args: v.string(), estimates: estimateFields })),
  },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; taskId: string; encoder: string; build?: string; chunks: { taskId: string; shortId: string; chunkKey: string; what: string; args: string; estimates: unknown }[] };
    ownMachine(ctx, who, a.machineId);
    const t = taskRow(ctx, a.taskId);
    if (!t || t.machine !== a.machineId || t.state !== "running" || t.kind !== "export") throw new Refusal("This export isn't running here.");
    if (a.chunks.length > 1000) throw new Refusal("At most 1000 chunks.");
    const now = ctx.now();
    const kept = new Map<string, Task>();
    for (const child of ctx.db.index(TASKS, "by_parent", { eq: [t.taskId], take: 2000 }))
      if (child.chunkKey !== undefined && (child.state === "done" || !ended(child))) kept.set(child.chunkKey as string, child);
    const children: string[] = [];
    let i = 0;
    for (const chunk of a.chunks) {
      const had = kept.get(chunk.chunkKey);
      if (had) {
        children.push(had.taskId as string);
        continue;
      }
      validId(chunk.taskId);
      if (!/^[a-z2-7]{5}$/.test(chunk.shortId)) throw new Refusal("Invalid short id.");
      ctx.db.insert(TASKS, {
        taskId: chunk.taskId,
        shortId: chunk.shortId,
        owner: t.owner,
        ...(t.ownerName === undefined ? {} : { ownerName: t.ownerName }),
        kind: "export-chunk",
        ...(t.projectId === undefined ? {} : { projectId: t.projectId }),
        ...(t.projectName === undefined ? {} : { projectName: t.projectName }),
        what: chunk.what.slice(0, 300),
        args: chunk.args.slice(0, 64_000),
        parent: t.taskId,
        chunkKey: chunk.chunkKey.slice(0, 200),
        state: "queued",
        attempts: 0,
        tried: [],
        ...(a.build === undefined ? {} : { build: a.build }),
        encoder: a.encoder,
        needs: needsOf("export-chunk"),
        estimates: chunk.estimates,
        // In order: earlier chunks first.
        createdAt: now + i++ / 1000,
        updatedAt: now,
      });
      children.push(chunk.taskId);
    }
    ctx.db.patch(TASKS, t._id, { split: true, encoder: a.encoder, step: `${children.length} chunks`, updatedAt: now });
    placeOwner(ctx, t.owner as string, now);
    return { children };
  },
};

/** What this machine is to run: what's placed on it and what it runs (its worker watches this live). */
const mine: MachinePort = {
  kind: "query",
  args: { machineId: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const machineId = args.machineId as string;
    ownMachine(ctx, who, machineId);
    return [...machineTasks(ctx, machineId, "running"), ...machineTasks(ctx, machineId, "placed")];
  },
};

/** The owner's machines that could render a chunk now, for deciding whether to split: when each is free, its speed and fetch time. */
const pool: MachinePort = {
  kind: "query",
  args: { machineId: v.string(), projectId: v.optional(v.string()), footageBytes: v.number(), build: v.optional(v.string()), encoder: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machineId: string; projectId?: string; footageBytes: number; build?: string; encoder: string };
    ownMachine(ctx, who, a.machineId);
    const now = ctx.now();
    const machines = ctx.db.index(MACHINES, "by_owner", { eq: [who.subject], take: 200 }).map(view);
    const busy = [...ownerTasks(ctx, who.subject, "running"), ...ownerTasks(ctx, who.subject, "placed")].map(taskView);
    const probe: TaskView = {
      taskId: "probe",
      owner: who.subject,
      kind: "export-chunk",
      state: "queued",
      tried: [],
      createdAt: now,
      encoder: a.encoder,
      estimates: { seconds: 1, memoryBytes: 0, footageBytes: a.footageBytes },
      ...(a.projectId === undefined ? {} : { projectId: a.projectId }),
      ...(a.build === undefined ? {} : { build: a.build }),
    };
    // One entry a slot (a boat cluster's workers each take chunks); a stopped boat cluster as it would be once woken.
    return machines.flatMap((m) => {
      const asleep = dormant(m, now);
      const seen = asleep ? { ...m, lastSeen: now } : m;
      if (ineligible(seen, probe, now) !== null || !m.small) return [];
      return lanes(m, busy).map((free, slot) => ({
        machineId: m.machineId,
        label: slotsOf(m) > 1 ? `${m.label} ${slot + 1}` : m.label,
        freeIn: free + (asleep ? WAKE_S : 0),
        spv: workSeconds(m, probe),
        fetchSeconds: fetchSeconds(m, probe),
      }));
    });
  },
};

/** What the queue wants, for scaling boat machines (Edit's farm/demand.ts): chunks waiting, their seconds of video, own machines free. */
const demand: MachinePort = {
  kind: "query",
  args: {},
  run(ctx, caller) {
    const who = person(caller);
    const now = ctx.now();
    const waiting = [...ownerTasks(ctx, who.subject, "queued"), ...ownerTasks(ctx, who.subject, "placed")].filter((t) => t.kind === "export-chunk");
    const running = ownerTasks(ctx, who.subject, "running");
    const machines = ctx.db.index(MACHINES, "by_owner", { eq: [who.subject], take: 200 });
    const free = machines.filter((m) => {
      const headroom = m.headroom as Headroom | undefined;
      return m.kind === "own" && m.status === "up" && m.env === "prod" && !down({ lastSeen: m.lastSeen as number }, now) && headroom?.small === true && headroom.power !== "battery" && !running.some((t) => t.machine === m.machineId && renders(t.kind as Kind) && t.split !== true);
    });
    return { chunkTasksWaiting: waiting.length, chunkSecondsWaiting: waiting.reduce((sum, t) => sum + (t.estimates as { seconds: number }).seconds, 0), ownMachinesFree: free.length };
  },
};

// ---------------------------------------------------------------- a person's calls

const create: MachinePort = {
  kind: "mutation",
  args: {
    taskId: v.string(),
    shortId: v.string(),
    kind: v.union(v.literal("agent"), v.literal("export"), v.literal("review"), v.literal("clean"), v.literal("frames"), v.literal("clip"), v.literal("thumb"), v.literal("command")),
    projectId: v.optional(v.string()),
    projectName: v.optional(v.string()),
    what: v.string(),
    args: v.string(),
    pinned: v.optional(v.string()),
    build: v.optional(v.string()),
    encoder: v.optional(v.string()),
    estimates: estimateFields,
  },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { taskId: string; shortId: string; kind: Kind; projectId?: string; projectName?: string; what: string; args: string; pinned?: string; build?: string };
    validId(a.taskId);
    if (a.projectId !== undefined) validId(a.projectId);
    if (!/^[a-z2-7]{5}$/.test(a.shortId)) throw new Refusal("Invalid short id.");
    if (a.what.length > 300 || a.args.length > 64_000 || (a.projectName?.length ?? 0) > 300 || (a.build?.length ?? 0) > 120) throw new Refusal("Invalid task.");
    if (a.kind === "command" && !isAdmin(who)) throw new Refusal("Admin access required.");
    // A thumbnail's turn is the team's thumbnail's, not a project's.
    if (a.kind !== "command" && a.kind !== "thumb" && a.projectId === undefined) throw new Refusal("Name the project.");
    if (taskRow(ctx, a.taskId)) throw new Refusal("Task already exists.");
    // Short ids are unique across the whole farm, every owner's.
    if (ctx.db.index(TASKS, "by_short", { eq: [a.shortId], take: 1 })[0]) throw new Refusal("Short id taken.");
    const pinned = a.pinned === undefined ? undefined : (findMachine(ctx, who, a.pinned, true).machineId as string);
    const now = ctx.now();
    const ownerName = nameOf(who);
    ctx.db.insert(TASKS, {
      ...args,
      pinned,
      owner: who.subject,
      ...(ownerName === undefined ? {} : { ownerName }),
      state: "queued",
      attempts: 0,
      tried: [],
      needs: needsOf(a.kind),
      createdAt: now,
      updatedAt: now,
    });
    placeOwner(ctx, who.subject, now);
    const t = taskRow(ctx, a.taskId)!;
    const m = t.machine === undefined ? null : machineRow(ctx, t.machine as string);
    return { taskId: t.taskId, shortId: t.shortId, state: t.state, machine: m ? shown(m) : null, why: t.why ?? null };
  },
};

const cancel: MachinePort = {
  kind: "mutation",
  args: { task: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const t = rootOf(ctx, findTask(ctx, who, args.task as string));
    if (ended(t)) return { taskId: t.taskId, shortId: t.shortId, state: t.state };
    end(ctx, t, "cancelled", { error: `Cancelled by ${nameOf(who) ?? "its owner"}.` }, ctx.now());
    return { taskId: t.taskId, shortId: t.shortId, state: "cancelled" };
  },
};

const retry: MachinePort = {
  kind: "mutation",
  args: { task: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const t = rootOf(ctx, findTask(ctx, who, args.task as string));
    if (t.state !== "failed" && t.state !== "cancelled") throw new Refusal(`It's ${t.state}, not failed or cancelled.`);
    const now = ctx.now();
    ctx.db.patch(TASKS, t._id, {
      state: "queued",
      machine: undefined,
      attempts: 0,
      tried: [],
      error: undefined,
      endedAt: undefined,
      leaseUntil: undefined,
      progress: undefined,
      step: undefined,
      split: undefined,
      updatedAt: now,
    });
    placeOwner(ctx, t.owner as string, now);
    return { taskId: t.taskId, shortId: t.shortId, state: taskRow(ctx, t.taskId as string)!.state };
  },
};

/** Onto another machine of the owner's: it goes there and nowhere else (a running one stops where it is and starts there). */
const move: MachinePort = {
  kind: "mutation",
  args: { task: v.string(), machine: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const t = rootOf(ctx, findTask(ctx, who, args.task as string));
    if (ended(t)) throw new Refusal(`It's ${t.state}: retry it first.`);
    const owner: Who = t.owner === who.subject ? who : { ...who, subject: t.owner as string, admin: false };
    const target = findMachine(ctx, owner, args.machine as string, true);
    const now = ctx.now();
    if (t.state === "running") requeue(ctx, t, undefined, now);
    ctx.db.patch(TASKS, t._id, { pinned: target.machineId, updatedAt: now });
    placeOwner(ctx, t.owner as string, now);
    const after = taskRow(ctx, t.taskId as string)!;
    return { taskId: t.taskId, shortId: t.shortId, state: after.state, machine: shown(target), why: after.why ?? null };
  },
};

function row(t: Task, names: Map<string, string>) {
  return {
    taskId: t.taskId,
    shortId: t.shortId,
    kind: t.kind,
    projectId: t.projectId ?? null,
    projectName: t.projectName ?? null,
    what: t.what,
    state: t.state,
    machine: t.machine === undefined ? null : (names.get(t.machine as string) ?? t.machine),
    pinned: t.pinned === undefined ? null : (names.get(t.pinned as string) ?? t.pinned),
    progress: t.progress ?? (t.state === "done" ? 1 : 0),
    step: t.step ?? null,
    why: t.why ?? null,
    error: t.error ?? null,
    attempts: t.attempts,
    owner: t.ownerName ?? t.owner,
    createdAt: t.createdAt,
    startedAt: t.startedAt ?? null,
    endedAt: t.endedAt ?? null,
    // What it made (a path, a review link, what the agent said), once done.
    result: t.state === "done" ? (t.result ?? null) : null,
  };
}
function machineNames(ctx: Ctx, tasks: Task[]): Map<string, string> {
  const names = new Map<string, string>();
  for (const id of new Set(tasks.flatMap((t) => [t.machine, t.pinned]).filter((one): one is string => one !== undefined))) {
    const m = machineRow(ctx, id);
    if (m) names.set(id, shown(m));
  }
  return names;
}
function withChunks(ctx: Ctx, t: Task, names: Map<string, string>) {
  if (t.split !== true) return { ...row(t, names), chunks: null };
  const children = ctx.db.index(TASKS, "by_parent", { eq: [t.taskId], take: 2000 });
  const live = children.filter((c) => c.state !== "cancelled" || t.state === "cancelled");
  const done = live.filter((c) => c.state === "done").length;
  const running = live.filter((c) => c.state === "running");
  const progress = live.length === 0 ? 0 : live.reduce((sum, c) => sum + (c.state === "done" ? 1 : ((c.progress as number | undefined) ?? 0)), 0) / live.length;
  return {
    ...row(t, names),
    progress: t.state === "done" ? 1 : Math.max((t.progress as number | undefined) ?? 0, progress * 0.95),
    chunks: { total: live.length, done, running: running.length, machines: new Set(running.map((c) => c.machine)).size },
  };
}

/** The queue as `edit tasks` and the app show it: your tasks (everyone's for an admin who asks), newest first, chunks folded into their export. */
const tasks: MachinePort = {
  kind: "query",
  args: { all: v.optional(v.boolean()), limit: v.optional(v.number()) },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { all?: boolean; limit?: number };
    const limit = Math.min(200, Math.max(1, Math.round(a.limit ?? 50)));
    const recent = a.all === true && isAdmin(who) ? ctx.db.index(TASKS, "by_created", { order: "desc", take: limit * 4 }) : ctx.db.index(TASKS, "by_owner_created", { eq: [who.subject], order: "desc", take: limit * 4 });
    const top = recent.filter((t) => t.parent === undefined).slice(0, limit);
    const names = machineNames(ctx, top);
    return top.map((t) => withChunks(ctx, t, names));
  },
};

/** One task in full: its request and result, and its chunks. */
const task: MachinePort = {
  kind: "query",
  args: { task: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const t = findTask(ctx, who, args.task as string);
    const children = ctx.db.index(TASKS, "by_parent", { eq: [t.taskId], take: 2000 });
    const names = machineNames(ctx, [t, ...children]);
    return {
      ...withChunks(ctx, t, names),
      args: t.args,
      result: t.result ?? null,
      parent: t.parent ?? null,
      chunkKey: t.chunkKey ?? null,
      leaseUntil: t.leaseUntil ?? null,
      children: children.map((c) => ({ ...row(c, names), chunkKey: c.chunkKey ?? null, result: c.result ?? null })),
    };
  },
};

const logs: MachinePort = {
  kind: "query",
  args: { task: v.string(), after: v.optional(v.number()) },
  run(ctx, caller, args) {
    const who = person(caller);
    const t = findTask(ctx, who, args.task as string);
    const after = (args.after as number | undefined) ?? 0;
    return ctx.db.index(LOGS, "by_task", { eq: [t.taskId], range: { gt: after }, take: 500 });
  },
};

/** Your machines (everyone's for an admin): up or down, what they hold and run. */
const machines: MachinePort = {
  kind: "query",
  args: {},
  run(ctx, caller) {
    const who = person(caller);
    const now = ctx.now();
    const rows = visibleMachines(ctx, who);
    const out = [];
    for (const m of rows.sort((a, b) => shown(a).localeCompare(shown(b)))) {
      const running = [];
      for (const id of (m.running as string[]).slice(0, 10)) {
        const t = taskRow(ctx, id);
        if (t && t.state === "running") running.push({ shortId: t.shortId, kind: t.kind, what: t.what, projectName: t.projectName ?? null, progress: t.progress ?? 0 });
      }
      out.push({
        machineId: m.machineId,
        name: shown(m),
        owner: m.ownerName ?? m.owner,
        mine: m.owner === who.subject,
        status: m.status === "kicked" ? "kicked" : down({ lastSeen: m.lastSeen as number }, now) ? "down" : m.status,
        kind: m.kind,
        env: m.env,
        build: m.build,
        platform: m.platform,
        cores: m.cores,
        memoryBytes: m.memoryBytes,
        gpu: m.gpu ?? null,
        encoders: m.encoders,
        claude: m.claude,
        lastSeen: m.lastSeen,
        headroom: m.headroom ? headroomOf(m.headroom as Record<string, unknown>) : null,
        footage: m.footage,
        supportDevice: m.supportDevice ?? null,
        running,
      });
    }
    return out;
  },
};

/**
 * kick (no work, no commands, its Edit sign-ins ended, until an admin unkicks it), unkick, drain (finishes what it
 * runs, takes nothing new), undrain, rename.
 *
 * Kick and unkick come back `Deferred`: the checks here, then the denial record in D1 (store.ts), then `complete`,
 * which makes the object's own changes as Convex made them, in the same order.
 */
const machine: MachinePort = {
  kind: "mutation",
  args: { machine: v.string(), action: v.union(v.literal("kick"), v.literal("unkick"), v.literal("drain"), v.literal("undrain"), v.literal("rename")), name: v.optional(v.string()) },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { machine: string; action: "kick" | "unkick" | "drain" | "undrain" | "rename"; name?: string };
    const m = findMachine(ctx, who, a.machine, false);
    if (m.owner !== who.subject && !isAdmin(who)) throw new Refusal("Only its owner or an admin can do that.");
    const now = ctx.now();
    if (a.action === "rename") {
      const name = (a.name ?? "").trim();
      if (name === "" || name.length > 80) throw new Refusal("A name is 1 to 80 characters.");
      ctx.db.patch(MACHINES, m._id, { name });
      return { name, status: m.status };
    }
    if (a.action === "unkick") {
      // Only an admin lets a removed machine back: its owner may be whoever took it.
      if (!isAdmin(who)) throw new Refusal("Only an admin can let a removed machine back.");
      if (m.status !== "kicked") throw new Refusal(`${shown(m)} wasn't removed.`);
      return new Deferred({ action: "unkick", machineId: m.machineId as string, by: who.subject, at: now }, (after) => unkicked(after, m._id, now));
    }
    if (m.status === "kicked") throw new Refusal(`${shown(m)} was removed already.`);
    if (a.action === "kick") return new Deferred({ action: "kick", machineId: m.machineId as string, by: who.subject, at: now }, (after) => kicked(after, m._id, who.subject, now));
    ctx.db.patch(MACHINES, m._id, { status: a.action === "drain" ? "draining" : "up" });
    placeOwner(ctx, m.owner as string, now);
    return { name: shown(m), status: a.action === "drain" ? "draining" : "up" };
  },
};

/** A kick's own effects, once its denial record is in D1: the machine marked, its work requeued, its support device off and its commands failed. */
export function kicked(ctx: Ctx, id: string, by: string, now: number): unknown {
  const m = ctx.db.get(MACHINES, id)!;
  ctx.db.patch(MACHINES, m._id, { status: "kicked", kickedBy: by, kickedAt: now, running: [] });
  for (const state of ["running", "placed"] as const) for (const t of machineTasks(ctx, m.machineId as string, state)) requeue(ctx, t, undefined, now);
  if (m.supportDevice !== undefined) {
    const device = ctx.db.unique("editSupportDevices", "by_device", [m.supportDevice]);
    if (device) {
      ctx.db.patch("editSupportDevices", device._id, { enabled: false, kicked: true, updatedAt: now });
      const queued = ctx.db.index("editSupportCommands", "by_device", { eq: [device.deviceId], take: 200 });
      for (const item of queued) if (item.state === "pending" || item.state === "claimed") ctx.db.patch("editSupportCommands", item._id, { state: "failed", detail: "An admin removed this device." });
    }
  }
  placeOwner(ctx, m.owner as string, now);
  return { name: shown(m), status: "kicked" };
}

/** An unkick's own effects, once the denial record is gone from D1: the machine up, its support device no longer marked (support stays off until its owner turns it on). */
export function unkicked(ctx: Ctx, id: string, now: number): unknown {
  const m = ctx.db.get(MACHINES, id)!;
  ctx.db.patch(MACHINES, m._id, { status: "up", kickedBy: undefined, kickedAt: undefined });
  if (m.supportDevice !== undefined) {
    const device = ctx.db.unique("editSupportDevices", "by_device", [m.supportDevice]);
    if (device?.kicked) ctx.db.patch("editSupportDevices", device._id, { kicked: false, updatedAt: now });
  }
  return { name: shown(m), status: "up" };
}

/** Each minute (the object's alarm): leases run out go back to the queue (or fail on the third), and tasks ended a month ago go with their logs. */
const sweep: MachinePort = {
  kind: "internal",
  args: {},
  run(ctx) {
    const now = ctx.now();
    const owners = new Set<string>();
    const expired = ctx.db.index(TASKS, "by_state_lease", { eq: ["running"], range: { lt: now }, take: 100 });
    for (const t of expired) {
      if (t.leaseUntil === undefined) continue;
      expire(ctx, t, now);
      owners.add(t.owner as string);
    }
    for (const owner of owners) placeOwner(ctx, owner, now);
    const old = ctx.db.index(TASKS, "by_ended", { range: { gte: 1, lt: now - KEEP_MS }, take: 50 });
    for (const t of old) {
      const lines = ctx.db.index(LOGS, "by_task", { eq: [t.taskId], take: 500 });
      for (const one of lines) ctx.db.delete(LOGS, one._id);
      if (lines.length < 500) ctx.db.delete(TASKS, t._id);
    }
    return { expired: expired.length, removed: old.length };
  },
};

export const FARM: Record<string, MachinePort> = { heartbeat, claim, renew, finish, release, log, split, mine, pool, demand, create, cancel, retry, move, tasks, task, logs, machines, machine, sweep };
