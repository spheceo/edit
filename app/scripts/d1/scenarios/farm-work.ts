import { beat, FARM_TABLES, HEADROOM, JJ, MARC, NOBODY, SPHE, START, task } from "./_machines";
import { scenario } from "./runner";

/**
 * The farm's everyday work (accounts' convex/editFarm.ts on Convex, db/machines/farm.ts in the Machines object):
 * heartbeat (new, again, its checks, a bad argument), create (placed where it finishes first, its checks, a short id
 * taken across owners, a task id again: a lost response retried), claim (one at a time, heavy and small, nothing
 * for a machine that isn't up or prod), renew (progress, a task that isn't its), log, finish (done, failed and tried
 * elsewhere, failed for good, the third failure), release, and the reads a machine and a person make (mine, pool,
 * demand, tasks, task, logs, machines).
 */

export default [
  scenario({
    name: "farm-heartbeat",
    tables: FARM_TABLES,
    start: START,
    steps: [
      { as: null, call: "editFarm:heartbeat", args: beat("mac-1"), note: "nobody signed in" },
      { as: NOBODY, call: "editFarm:heartbeat", args: beat("mac-1"), note: "without Edit" },
      { as: JJ, call: "editFarm:heartbeat", args: { ...beat("mac-1"), extra: 1 }, note: "an argument it doesn't take" },
      { as: JJ, call: "editFarm:heartbeat", args: { ...beat("mac-1"), headroom: { ...HEADROOM, power: "solar" } }, note: "a power it doesn't know" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("bad id!"), note: "an id that isn't one" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { label: "  " }), note: "no label" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { supportDevice: "dev 1" }), note: "a support device that isn't an id" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { gpu: "Apple M4", supportDevice: "dev-1", encoders: ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j".repeat(50)] }) },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { slots: 4 }), wait: 15_000, note: "slots on an own machine: none" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("boat-1", { kind: "boat", slots: 99, claude: true, footage: { totalBytes: 5, projects: [{ id: "p".repeat(200), bytes: 5, complete: true }] } }), note: "a boat: its slots kept to 64, never Claude" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("boat-1", { kind: "boat" }), wait: 15_000, note: "a boat that stops saying slots" },
      { as: JJ, call: "editFarm:machines", kind: "query" },
      { as: MARC, call: "editFarm:machines", kind: "query", note: "someone else's: none" },
      { as: SPHE, call: "editFarm:machines", kind: "query", wait: 120_000, note: "an admin sees every one; down after a minute" },
    ],
  }),
  scenario({
    name: "farm-create-claim-finish",
    tables: FARM_TABLES,
    start: START,
    steps: [
      { as: JJ, call: "editFarm:create", args: task(1), note: "no machine yet: queued with why" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1") },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-2", { speeds: { exportSpv: 0.05 } }), note: "a faster machine" },
      { as: JJ, call: "editFarm:create", args: task(2), note: "placed where it's done first" },
      { as: JJ, call: "editFarm:create", args: task(2), note: "the same task again (a lost response retried)" },
      { as: MARC, call: "editFarm:create", args: task(3, { shortId: task(2).shortId }), note: "a short id another owner holds" },
      { as: JJ, call: "editFarm:create", args: task(4, { shortId: "ABCDE" }), note: "a short id that isn't base32" },
      { as: JJ, call: "editFarm:create", args: task(5, { projectId: undefined }), note: "no project" },
      { as: JJ, call: "editFarm:create", args: task(6, { kind: "command", projectId: undefined }), note: "a command, not an admin" },
      { as: JJ, call: "editFarm:create", args: task(7, { what: "x".repeat(301) }), note: "too long" },
      { as: JJ, call: "editFarm:create", args: task(8, { kind: "export-chunk" }), note: "a chunk isn't made by hand" },
      { as: JJ, call: "editFarm:create", args: task(9, { pinned: "nowhere" }), note: "pinned to a machine there isn't" },
      { as: JJ, call: "editFarm:create", args: task(10, { pinned: "mac-1", kind: "agent", what: "Cut the intro" }), note: "pinned, an agent turn" },
      { as: JJ, call: "editFarm:mine", args: { machineId: "mac-2" } },
      { as: MARC, call: "editFarm:mine", args: { machineId: "mac-2" }, note: "not his machine" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-2", small: true, heavy: false }, note: "heavy work, but it may only take small" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-2", small: true, heavy: true } },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-2", small: true, heavy: true }, note: "one render at a time" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true }, note: "the export placed on mac-1" },
      { as: JJ, call: "editFarm:renew", args: { machineId: "mac-2", taskId: "task-1", progress: 1.5, step: "s".repeat(300) } },
      { as: JJ, call: "editFarm:renew", args: { machineId: "mac-1", taskId: "task-1" }, note: "not where it runs" },
      { as: JJ, call: "editFarm:renew", args: { machineId: "mac-2", taskId: "task-404" }, note: "gone" },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-2", taskId: "task-1", lines: [{ at: START + 20_000, line: "started" }, { at: START + 21_000, line: "l".repeat(2500) }] } },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-1", taskId: "task-1", lines: [{ at: START, line: "not mine" }] }, note: "not its task" },
      { as: JJ, call: "editFarm:logs", args: { task: "task-1" } },
      { as: JJ, call: "editFarm:logs", args: { task: "task-1", after: START + 20_000 } },
      { as: JJ, call: "editFarm:pool", args: { machineId: "mac-1", projectId: "p1", footageBytes: 1e9, encoder: "sw-x264" } },
      { as: JJ, call: "editFarm:demand" },
      { as: JJ, call: "editFarm:finish", args: { machineId: "mac-2", taskId: "task-1", ok: false, error: "ffmpeg died" }, note: "failed: tried elsewhere" },
      { as: JJ, call: "editFarm:finish", args: { machineId: "mac-1", taskId: "task-2", ok: false, error: "e".repeat(2100), retry: false }, note: "failed for good, said once" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true }, note: "the failed export again, elsewhere" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true }, note: "the pinned agent turn: not a render, so beside it" },
      { as: JJ, call: "editFarm:finish", args: { machineId: "mac-1", taskId: "task-10", ok: true, result: "Done: cut 3 s" } },
      { as: JJ, call: "editFarm:finish", args: { machineId: "mac-1", taskId: "task-10", ok: true }, note: "finished twice (a lost response)" },
      { as: JJ, call: "editFarm:tasks", kind: "query" },
      { as: JJ, call: "editFarm:task", args: { task: "task-2" } },
      { as: JJ, call: "editFarm:task", args: { task: task(10).shortId as string } },
      { as: JJ, call: "editFarm:task", args: { task: "qa" }, note: "a prefix too short" },
      { as: MARC, call: "editFarm:task", args: { task: "task-2" }, note: "not his" },
      { as: SPHE, call: "editFarm:task", args: { task: "task-2" }, note: "an admin's" },
      { as: SPHE, call: "editFarm:tasks", args: { all: true, limit: 0 }, note: "an admin's, everyone's" },
      { as: JJ, call: "editFarm:machines", kind: "query" },
    ],
  }),
];
