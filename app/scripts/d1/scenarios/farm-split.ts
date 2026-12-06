import { beat, chunk, FARM_TABLES, JJ, START, task } from "./_machines";
import { scenario } from "./runner";

/**
 * An export split into chunks (editFarm:split) and what follows from it: its checks (not running here, more than
 * 1000, a bad short id halfway, which rolls the whole split back), a split sent again after its response was lost
 * (the keys already made are kept, not made again), chunks placed across machines and claimed, a chunk's failure
 * failing its export and cancelling the rest (the cascade), a cancel of the export cancelling every chunk, a retry
 * of a cancelled export, and the reads that fold chunks into their export (tasks, task, demand, pool).
 */

const chunks = (parent: string, from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => chunk(parent, from + i));
const split = (parent: string, list: unknown[], over: Record<string, unknown> = {}) => ({ machineId: "mac-1", taskId: parent, encoder: "sw-x264", build: "nightly-120", chunks: list, ...over });

export default [
  scenario({
    name: "farm-split",
    tables: FARM_TABLES,
    start: START,
    steps: [
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1") },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-2") },
      { as: JJ, call: "editFarm:heartbeat", args: beat("boat-1", { kind: "boat", slots: 3, encoders: ["sw-x264"] }) },
      { as: JJ, call: "editFarm:create", args: task(1) },
      { as: JJ, call: "editFarm:split", args: split("task-1", chunks("task-1", 1, 3)), note: "not running yet" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true } },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-2", small: true, heavy: true } },
      { as: JJ, call: "editFarm:pool", args: { machineId: "mac-1", projectId: "p1", footageBytes: 1e9, encoder: "sw-x264", build: "nightly-120" } },
      { as: JJ, call: "editFarm:split", args: split("task-1", chunks("task-1", 1, 1001)), note: "more than 1000" },
      { as: JJ, call: "editFarm:split", args: split("task-1", [...chunks("task-1", 1, 2), chunk("task-1", 3, { shortId: "BAD" })]), note: "a bad short id after two: none kept" },
      { as: JJ, call: "editFarm:split", args: split("task-1", [chunk("task-1", 1, { taskId: "bad id" })]), note: "a bad chunk id" },
      { as: JJ, call: "editFarm:split", args: split("task-1", chunks("task-1", 1, 6)) },
      { as: JJ, call: "editFarm:split", args: split("task-1", chunks("task-1", 1, 6)), note: "again: its response was lost" },
      { as: JJ, call: "editFarm:demand" },
      { as: JJ, call: "editFarm:mine", args: { machineId: "boat-1" } },
      { as: JJ, call: "editFarm:claim", args: { machineId: "boat-1", small: true, heavy: true }, note: "a boat's first slot" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "boat-1", small: true, heavy: true }, note: "its second" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "boat-1", small: true, heavy: true }, note: "its third" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "boat-1", small: true, heavy: true }, note: "full" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-2", small: true, heavy: true }, note: "mac-2 already renders one" },
      { as: JJ, call: "editFarm:renew", args: { machineId: "boat-1", taskId: "task-1-c1", progress: 0.5 } },
      { as: JJ, call: "editFarm:finish", args: { machineId: "boat-1", taskId: "task-1-c2", ok: true, result: "r2" } },
      { as: JJ, call: "editFarm:tasks", kind: "query", note: "chunks folded into their export" },
      { as: JJ, call: "editFarm:task", args: { task: "task-1" } },
      { as: JJ, call: "editFarm:split", args: split("task-1", [...chunks("task-1", 1, 6), ...chunks("task-1", 7, 8)]), note: "split again with two more: the done one and those going kept" },
      { as: JJ, call: "editFarm:finish", args: { machineId: "boat-1", taskId: "task-1-c3", ok: false, error: "no disk", retry: false }, note: "a chunk failed: its export fails, the rest cancelled" },
      { as: JJ, call: "editFarm:task", args: { task: "task-1" } },
      { as: JJ, call: "editFarm:renew", args: { machineId: "boat-1", taskId: "task-1-c1" }, note: "a cancelled chunk: not its to run" },
      { as: JJ, call: "editFarm:retry", args: { task: "task-1-c1" }, note: "retry of a chunk: its export" },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true } },
      { as: JJ, call: "editFarm:split", args: split("task-1", chunks("task-1", 1, 4)), note: "a split after the retry: only done chunks kept" },
      { as: JJ, call: "editFarm:cancel", args: { task: "task-1" }, note: "cancel: the export and every chunk" },
      { as: JJ, call: "editFarm:cancel", args: { task: "task-1" }, note: "cancelled twice" },
      { as: JJ, call: "editFarm:tasks", args: { limit: 3 } },
      { as: JJ, call: "editFarm:task", args: { task: "task-1" } },
    ],
  }),
];
