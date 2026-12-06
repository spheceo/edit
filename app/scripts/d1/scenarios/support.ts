import { JJ, MARC, NOBODY, SPHE, START, SUPPORT_TABLES } from "./_machines";
import { scenario } from "./runner";

/**
 * Remote support (accounts' convex/editSupport.ts on Convex, db/machines/support.ts in the Machines object): a Mac
 * registers its device (new, again, another account's, a first start's registration retried after its answer was
 * lost, turned off with its pending commands failed), checks in, an admin asks for an update, diagnostics, a resume
 * or a run (each one's checks: an admin only, a device with support on, a command id once, one update at a time), the
 * Mac reads what's pending (by the kinds it knows, none once expired or off), claims each once, finishes it (a
 * timed-out claim failed while pending, a completion never without a claim, the same finish twice), and the reads
 * (claimed, history, devices) with who may see them.
 */

const MINUTE = 60_000;

export default [
  scenario({
    name: "support-commands",
    tables: SUPPORT_TABLES,
    start: START,
    steps: [
      { as: null, call: "editSupport:register", args: { deviceId: "dev-j", label: "JJ's Mac", build: "nightly-120", enabled: true }, note: "nobody signed in" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev j", label: "JJ's Mac", build: "nightly-120", enabled: true }, note: "not an id" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-j", label: " ", build: "nightly-120", enabled: true }, note: "no label" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-j", label: "JJ's Mac", build: "nightly-120" }, note: "no enabled" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-j", label: "JJ's Mac", build: "nightly-120", enabled: true, onlyIfNew: true } },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-j", label: "JJ's Mac", build: "nightly-121", enabled: false, onlyIfNew: true }, note: "a first start's retry: changes nothing" },
      { as: MARC, call: "editSupport:register", args: { deviceId: "dev-j", label: "Marc's", build: "nightly-120", enabled: true }, note: "another account's device" },
      { as: MARC, call: "editSupport:register", args: { deviceId: "dev-m", label: "Marc's Mac", build: "nightly-119", enabled: false } },
      { as: JJ, call: "editSupport:checkIn", args: { deviceId: "dev-j", label: "J".repeat(130), build: "nightly-121" } },
      { as: MARC, call: "editSupport:checkIn", args: { deviceId: "dev-j", label: "x", build: "y" }, note: "not his" },
      { as: JJ, call: "editSupport:requestUpdate", args: { deviceId: "dev-j", commandId: "cmd-1" }, note: "not an admin" },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-m", commandId: "cmd-1" }, note: "support off" },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-j", commandId: "bad id" } },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-j", commandId: "cmd-1" } },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-j", commandId: "cmd-1" }, note: "the same command again (a lost response)" },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-j", commandId: "cmd-2" }, note: "one pending already" },
      { as: SPHE, call: "editSupport:requestAction", args: { deviceId: "dev-j", commandId: "cmd-3", kind: "resume" }, note: "resume of no project" },
      { as: SPHE, call: "editSupport:requestAction", args: { deviceId: "dev-j", commandId: "cmd-3", kind: "resume", projectId: "bad id" } },
      { as: SPHE, call: "editSupport:requestAction", args: { deviceId: "dev-j", commandId: "cmd-3", kind: "resume", projectId: "p1" } },
      { as: SPHE, call: "editSupport:requestAction", args: { deviceId: "dev-j", commandId: "cmd-4", kind: "diagnostics" } },
      { as: SPHE, call: "editSupport:requestAction", args: { deviceId: "dev-j", commandId: "cmd-5", kind: "update" }, note: "not an action" },
      { as: SPHE, call: "editSupport:requestRun", args: { deviceId: "dev-j", commandId: "cmd-6", payload: "" }, note: "an empty request" },
      { as: SPHE, call: "editSupport:requestRun", args: { deviceId: "dev-j", commandId: "cmd-6", payload: "x".repeat(64_001) }, note: "too long" },
      { as: SPHE, call: "editSupport:requestRun", args: { deviceId: "dev-j", commandId: "cmd-6", payload: '{"shell":"uptime"}', minutes: 0.2 }, note: "a minute at least" },
      { as: { ...SPHE, name: undefined }, call: "editSupport:requestRun", args: { deviceId: "dev-j", commandId: "cmd-7", payload: '{"shell":"df"}', minutes: 600 }, note: "an hour at most, no name" },
      { as: JJ, call: "editSupport:pending", args: { deviceId: "dev-j" }, note: "an old build: updates only" },
      { as: JJ, call: "editSupport:pending", args: { deviceId: "dev-j", kinds: ["update", "diagnostics", "resume", "run"] } },
      { as: JJ, call: "editSupport:pending", args: { deviceId: "dev-j", kinds: ["teleport"] }, note: "a kind it doesn't know" },
      { as: MARC, call: "editSupport:pending", args: { deviceId: "dev-j", kinds: ["run"] }, note: "not his: nothing" },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-j", commandId: "cmd-1" } },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-j", commandId: "cmd-1" }, note: "claimed once only" },
      { as: MARC, call: "editSupport:claim", args: { deviceId: "dev-j", commandId: "cmd-4" }, note: "not his" },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-m", commandId: "cmd-4" }, note: "another device" },
      { as: SPHE, call: "editSupport:requestUpdate", args: { deviceId: "dev-j", commandId: "cmd-8" }, note: "one in progress" },
      { as: JJ, call: "editSupport:claimed", args: { deviceId: "dev-j" } },
      { as: MARC, call: "editSupport:claimed", args: { deviceId: "dev-j" }, note: "not his" },
      { as: JJ, call: "editSupport:finish", args: { deviceId: "dev-j", commandId: "cmd-4", state: "complete", detail: "done", build: "nightly-121" }, note: "complete without a claim" },
      { as: JJ, call: "editSupport:finish", args: { deviceId: "dev-j", commandId: "cmd-4", state: "failed", detail: "timed out", build: "nightly-121" }, note: "a timed-out claim failed while pending" },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-j", commandId: "cmd-4" }, note: "the late claim: harmless" },
      { as: JJ, call: "editSupport:finish", args: { deviceId: "dev-j", commandId: "cmd-1", state: "complete", detail: "d".repeat(600), build: "b".repeat(130) } },
      { as: JJ, call: "editSupport:finish", args: { deviceId: "dev-j", commandId: "cmd-1", state: "complete", detail: "again", build: "nightly-122" }, note: "finished twice" },
      { as: JJ, call: "editSupport:finish", args: { deviceId: "dev-j", commandId: "cmd-1", state: "failed", detail: "late", build: "nightly-122" }, note: "failed after it completed" },
      { as: MARC, call: "editSupport:finish", args: { deviceId: "dev-j", commandId: "cmd-6", state: "failed", detail: "x", build: "y" }, note: "not his" },
      { as: JJ, call: "editSupport:finish", args: { deviceId: "dev-j", commandId: "cmd-404", state: "failed", detail: "x", build: "y" }, note: "no such command" },
      { as: JJ, call: "editSupport:claim", args: { deviceId: "dev-j", commandId: "cmd-6" }, wait: 2 * MINUTE, note: "expired: its minute is up" },
      { as: JJ, call: "editSupport:pending", args: { deviceId: "dev-j", kinds: ["update", "diagnostics", "resume", "run"] }, note: "the expired gone, the rest still in time" },
      { as: JJ, call: "editSupport:register", args: { deviceId: "dev-j", label: "JJ's Mac", build: "nightly-122", enabled: false }, note: "turned off: pending failed" },
      { as: JJ, call: "editSupport:pending", args: { deviceId: "dev-j", kinds: ["run"] }, note: "off: nothing" },
      { as: SPHE, call: "editSupport:requestRun", args: { deviceId: "dev-j", commandId: "cmd-9", payload: "{}" }, note: "off" },
      { as: JJ, call: "editSupport:history", args: { deviceId: "dev-j" } },
      { as: SPHE, call: "editSupport:history", args: { deviceId: "dev-j" }, note: "an admin's" },
      { as: MARC, call: "editSupport:history", args: { deviceId: "dev-j" }, note: "not his" },
      { as: JJ, call: "editSupport:history", args: { deviceId: "dev-404" } },
      { as: SPHE, call: "editSupport:devices", kind: "query" },
      { as: JJ, call: "editSupport:devices", kind: "query", note: "not an admin" },
      { as: NOBODY, call: "editSupport:devices", kind: "query", note: "without Edit" },
    ],
  }),
];
