import { beat, chunk, FARM_TABLES, HEADROOM, JJ, MARC, SPHE, START, SUPPORT_TABLES, task } from "./_machines";
import { scenario } from "./runner";

/**
 * The farm's and remote support's branches the everyday scenarios don't reach (editFarm.ts, editSupport.ts): a task
 * found by a prefix that names several or by capitals, a chunk moved or its logs read through its export, a retry of
 * one that's done, the list's limit kept to 1..200, an admin renaming and draining someone else's machine and a name
 * too long, a machine signed in by someone else while work was only placed on it, a small task on a machine that may
 * only take heavy, a stopped boat cluster counted for a split as it would be once woken, the sweep removing a month-old
 * task whose log is longer than one sweep takes (500 lines), a kicked machine whose support device was never
 * registered, and support's update checks that look only at a pending update still in time and a claimed update (not
 * another kind), with support turned back on after it was off.
 */

const MONTH = 31 * 86_400_000;
const lines = (from: number) => Array.from({ length: 100 }, (_, i) => ({ at: START + from + i, line: `line ${from + i}` }));

export default [
  scenario({
    name: "farm-edges",
    tables: FARM_TABLES,
    start: START,
    steps: [
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1") },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-2") },
      { as: JJ, call: "editFarm:create", args: task(1, { shortId: "qzzaa" }) },
      { as: JJ, call: "editFarm:create", args: task(2, { shortId: "qzzab", kind: "agent", projectId: "p2" }) },
      { as: JJ, call: "editFarm:task", args: { task: "qzz" }, note: "a prefix that names two" },
      { as: JJ, call: "editFarm:task", args: { task: "QZZAB" }, note: "a short id in capitals" },
      { as: MARC, call: "editFarm:task", args: { task: "qzz" }, note: "not his: none" },
      { as: JJ, call: "editFarm:tasks", args: { limit: 500 }, note: "at most 200" },
      { as: JJ, call: "editFarm:tasks", args: { limit: 1.4 }, note: "rounded" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-2", action: "rename", name: "Edit Bay" }, note: "an admin names someone else's" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "edit bay", action: "rename", name: "x".repeat(81) }, note: "too long" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "edit-bay", action: "drain" }, note: "an admin drains it" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "edit-bay", action: "undrain" } },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: false, heavy: true }, note: "may only take heavy: the export, not the turn" },
      { as: JJ, call: "editFarm:split", args: { machineId: "mac-1", taskId: "task-1", encoder: "sw-x264", chunks: [chunk("task-1", 1), chunk("task-1", 2)] } },
      { as: JJ, call: "editFarm:move", args: { task: "task-1-c1", machine: "edit bay" }, note: "a chunk: its export moves" },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-2", taskId: "task-1", lines: lines(0) }, note: "not where it runs now: still logged" },
      { as: JJ, call: "editFarm:logs", args: { task: "task-1-c1" }, note: "a chunk's own log" },
      { as: JJ, call: "editFarm:retry", args: { task: "task-2" }, note: "queued: not failed" },
      { as: MARC, call: "editFarm:heartbeat", args: beat("mac-2"), note: "Marc signs in on it: JJ's work placed there goes elsewhere" },
      { as: JJ, call: "editFarm:tasks", kind: "query" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("boat-1", { kind: "boat", slots: 2, encoders: ["sw-x264"] }) },
      { as: JJ, call: "editFarm:pool", args: { machineId: "mac-1", footageBytes: 1e9, encoder: "sw-x264" }, wait: 5 * 60_000, note: "the boat stopped: counted as woken" },
      { as: JJ, call: "editFarm:demand" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1") },
      { as: JJ, call: "editFarm:cancel", args: { task: "task-2" } },
      { as: JJ, call: "editFarm:retry", args: { task: "task-2" } },
      { as: JJ, call: "editFarm:claim", args: { machineId: "mac-1", small: true, heavy: true } },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-1", taskId: "task-2", lines: lines(0) } },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-1", taskId: "task-2", lines: lines(100) } },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-1", taskId: "task-2", lines: lines(200) } },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-1", taskId: "task-2", lines: lines(300) } },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-1", taskId: "task-2", lines: [...lines(400), ...lines(500)] }, note: "at most 100 a call" },
      { as: JJ, call: "editFarm:log", args: { machineId: "mac-1", taskId: "task-2", lines: lines(600) } },
      { as: JJ, call: "editFarm:finish", args: { machineId: "mac-1", taskId: "task-2", ok: true, result: "said" } },
      { as: JJ, call: "editFarm:retry", args: { task: "task-2" }, note: "done: not failed" },
      { as: null, call: "editFarm:sweep", wait: MONTH, note: "600 lines: 500 go, the task stays" },
      { as: JJ, call: "editFarm:logs", args: { task: "task-2" } },
      { as: null, call: "editFarm:sweep", note: "the rest, and the task" },
      { as: JJ, call: "editFarm:task", args: { task: "task-2" } },
    ],
  }),
  scenario({
    name: "farm-edges-support",
    tables: [...FARM_TABLES, ...SUPPORT_TABLES, "accountKicked"],
    start: START,
    steps: [
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-120", enabled: true } },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-1", commandId: "u-1" } },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-1", commandId: "u-2" }, wait: 61 * 60_000, note: "the first one's hour is up: another may be asked" },
      { as: SPHE, call: "editSupport:requestAction", args: { deviceId: "dev-1", commandId: "d-1", kind: "diagnostics" } },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-1", commandId: "d-1" } },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-1", commandId: "u-1" }, note: "expired" },
      { as: JJ, call: "editSupport:finish", args: { deviceId: "dev-1", commandId: "u-2", state: "failed", detail: "no", build: "nightly-120" } },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-1", commandId: "u-3" }, note: "a claimed diagnostics isn't an update in progress" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-120", enabled: false } },
      { as: JJ, call: "editSupport:checkIn", args: { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-121" }, note: "off: says so" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-1", label: "JJ's Mac", build: "nightly-121", enabled: true }, note: "on again" },
      { as: JJ, call: "editSupport:claimed", args: { deviceId: "dev-1" } },
      { as: JJ, call: "editSupport:history", args: { deviceId: "dev-1" } },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-1", { supportDevice: "dev-never" }), note: "a support device never registered" },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-2", { supportDevice: "dev-1", headroom: { ...HEADROOM, userActive: true } }) },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-1", action: "kick" }, note: "no device to turn off" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-1", action: "unkick" } },
      { as: JJ, call: "editFarm:heartbeat", args: beat("mac-2"), note: "a heartbeat without its device keeps the one it had" },
      { as: SPHE, call: "editFarm:machine", args: { machine: "mac-2", action: "kick" }, note: "its device off, its claimed diagnostics failed" },
      { as: SPHE, call: "editFarm:machines", kind: "query" },
      { as: SPHE, call: "editSupport:devices", kind: "query" },
    ],
  }),
];
