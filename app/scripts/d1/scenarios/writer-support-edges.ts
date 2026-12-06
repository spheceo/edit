import { START } from "./cast/people";
import { scenario } from "./runner";

/**
 * Writer's remote support at its edges, beside writer-support.ts: a command at
 * exactly ten minutes (still waiting a millisecond before, gone at the
 * minute: `expiresAt` is the first moment it can't be claimed), what a
 * restart finds when it had claimed several (soonest to expire first), a
 * command asked for after someone else signed in on the Mac (theirs), and the
 * old owner's claimed command, which they can no longer report.
 */

const OPERATOR = { sub: "person-a", admin: true };
const OWNER = { sub: "person-o", admin: false };
const OTHER = { sub: "person-x", admin: false };
const KINDS = ["diagnostics", "resume"];
const ask = (commandId: string, kind = "diagnostics") => ({ actor: OPERATOR, deviceId: "mac-1", commandId, kind, ...(kind === "resume" ? { scriptId: "s-1" } : {}) });

export default scenario({
  name: "writer-support-edges",
  tables: ["writerSupportDevices", "writerSupportCommands"],
  start: START,
  steps: [
    { as: null, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac-1", label: "Studio", build: "1.0" } },
    { as: null, call: "writerSupport:requestAction", args: ask("cmd-1") },
    { as: null, call: "writerSupport:requestAction", args: ask("cmd-2", "resume") },
    { as: null, call: "writerSupport:requestAction", args: ask("cmd-3") },
    { as: null, call: "writerSupport:claim", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-3" } },
    { as: null, call: "writerSupport:claim", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-2" } },
    { as: null, call: "writerSupport:claimed", kind: "query", args: { actor: OWNER, deviceId: "mac-1" }, note: "two claimed: soonest to expire first" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OWNER, deviceId: "mac-1", kinds: KINDS }, wait: 594_999, note: "a millisecond before cmd-1's ten minutes" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OWNER, deviceId: "mac-1", kinds: KINDS }, wait: 1, note: "at its ten minutes" },
    { as: null, call: "writerSupport:claim", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1" }, wait: 0, note: "at its ten minutes" },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1", state: "failed", detail: "too late", build: "1.1" }, wait: 0, note: "an expired pending one may still be failed" },
    { as: null, call: "writerSupport:register", args: { actor: OTHER, deviceId: "mac-1", label: "Studio (X)", build: "2.0" }, note: "someone else signs in on it" },
    { as: null, call: "writerSupport:requestAction", args: ask("cmd-4") },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-3", state: "complete", detail: "done", build: "1.1" }, note: "the old owner's claim: no longer theirs to report" },
    { as: null, call: "writerSupport:claimed", kind: "query", args: { actor: OWNER, deviceId: "mac-1" }, note: "the old owner" },
    { as: null, call: "writerSupport:claimed", kind: "query", args: { actor: OTHER, deviceId: "mac-1" }, note: "the new owner: not the old owner's" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OTHER, deviceId: "mac-1", kinds: ["diagnostics"] } },
    { as: null, call: "writerSupport:claim", args: { actor: OTHER, deviceId: "mac-1", commandId: "cmd-4" } },
    { as: null, call: "writerSupport:finish", args: { actor: OTHER, deviceId: "mac-1", commandId: "cmd-4", state: "complete", detail: "ok", build: "2.1" } },
    { as: null, call: "writerSupport:history", kind: "query", args: { actor: OTHER, deviceId: "mac-1" } },
  ],
});
