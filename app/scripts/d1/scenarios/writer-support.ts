import { START } from "./cast/people";
import { scenario } from "./runner";

/**
 * Writer's remote support (db/ports/writer-support.ts) against accounts'
 * convex/writerSupport.ts, every function: `register`, `devices`,
 * `requestAction`, `pending`, `claim`, `claimed`, `finish`, `history`. Who's
 * asking is Writer's relay's `actor` (no caller). A Mac registers, an admin
 * asks it for diagnostics and a resume, the Mac claims one (twice: one
 * `true`), finishes it (twice: a lost response), fails the other unclaimed;
 * someone else signs in on the Mac and the first owner's commands stop
 * reaching it; a command expires after ten minutes. Every refusal is
 * Convex's bare message. Every row is made by a step, so the documents the
 * queries answer (their `_creationTime` included) are made the same way.
 */

const OPERATOR = { sub: "person-a", admin: true };
const OWNER = { sub: "person-o", admin: false };
const OTHER = { sub: "person-x", admin: false };
const ANYONE = { sub: "", admin: false };
const KINDS = ["diagnostics", "resume"];

export default scenario({
  name: "writer-support",
  tables: ["writerSupportDevices", "writerSupportCommands"],
  start: START,
  steps: [
    { as: null, call: "writerSupport:devices", kind: "query", args: { actor: OPERATOR }, note: "none yet" },
    { as: null, call: "writerSupport:register", args: { actor: ANYONE, deviceId: "mac-1", label: "Studio", build: "1.0" }, note: "nobody signed in" },
    { as: null, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac-1", label: "Studio", build: "1.0" } },
    { as: null, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac-1", label: "Studio", build: "1.1" }, note: "again, a new build" },
    { as: null, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac/1", label: "Studio", build: "1.0" } },
    { as: null, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac-2", label: "  ", build: "1.0" } },
    { as: null, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac-2", label: "Laptop", build: "b".repeat(121) } },
    { as: null, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac-2", label: "Laptop" }, note: "no build" },
    { as: { sub: "person-o", admin: false, perms: ["use"] }, call: "writerSupport:register", args: { actor: OWNER, deviceId: "mac-2", label: "Laptop", build: "1" }, note: "a caller: not something it takes" },
    { as: null, call: "writerSupport:devices", kind: "query", args: { actor: OWNER }, note: "not an admin" },
    { as: null, call: "writerSupport:devices", kind: "query", args: { actor: OPERATOR } },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd-1", kind: "diagnostics" } },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd-1", kind: "diagnostics" }, note: "the same command again" },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd-2", kind: "resume" }, note: "a resume names its script" },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd-2", kind: "resume", scriptId: "s 1" } },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd-2", kind: "resume", scriptId: "s-1" } },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-9", commandId: "cmd-9", kind: "diagnostics" }, note: "no such Mac" },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd/9", kind: "diagnostics" } },
    { as: null, call: "writerSupport:requestAction", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-9", kind: "diagnostics" }, note: "not an admin" },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd-9", kind: "agent" }, note: "a kind there isn't" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OWNER, deviceId: "mac-1", kinds: ["diagnostics"] }, note: "an older build: diagnostics only" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OWNER, deviceId: "mac-1", kinds: KINDS } },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OTHER, deviceId: "mac-1", kinds: KINDS }, note: "not their Mac" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: ANYONE, deviceId: "mac-1", kinds: KINDS } },
    { as: null, call: "writerSupport:claim", args: { actor: OTHER, deviceId: "mac-1", commandId: "cmd-1" }, note: "not their Mac" },
    { as: null, call: "writerSupport:claim", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1" } },
    { as: null, call: "writerSupport:claim", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1" }, note: "again: already claimed" },
    { as: null, call: "writerSupport:claim", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-8" }, note: "no such command" },
    { as: null, call: "writerSupport:claimed", kind: "query", args: { actor: OWNER, deviceId: "mac-1" }, note: "after a restart: what it claimed" },
    { as: null, call: "writerSupport:claimed", kind: "query", args: { actor: OTHER, deviceId: "mac-1" } },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-2", state: "complete", detail: "done", build: "1.2" }, note: "never claimed: can't complete" },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-2", state: "failed", detail: "Writer closed", build: "1.2" }, note: "a pending one may fail" },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1", state: "complete", detail: "d".repeat(2500), build: "2".repeat(130) }, note: "detail and build cut" },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1", state: "complete", detail: "again", build: "9" }, note: "again (a lost response): nothing changes" },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1", state: "failed", detail: "late", build: "9" }, note: "already complete" },
    { as: null, call: "writerSupport:finish", args: { actor: OTHER, deviceId: "mac-1", commandId: "cmd-1", state: "failed", detail: "x", build: "9" } },
    { as: null, call: "writerSupport:finish", args: { actor: OWNER, deviceId: "mac-1", commandId: "cmd-1", state: "claimed", detail: "x", build: "9" }, note: "a state it can't be given" },
    { as: null, call: "writerSupport:history", kind: "query", args: { actor: OWNER, deviceId: "mac-1" } },
    { as: null, call: "writerSupport:register", args: { actor: OTHER, deviceId: "mac-1", label: "Studio (X)", build: "1.3" }, note: "someone else signs in on it" },
    { as: null, call: "writerSupport:requestAction", args: { actor: OPERATOR, deviceId: "mac-1", commandId: "cmd-3", kind: "diagnostics" } },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OWNER, deviceId: "mac-1", kinds: KINDS }, note: "no longer theirs" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OTHER, deviceId: "mac-1", kinds: KINDS } },
    { as: null, call: "writerSupport:history", kind: "query", args: { actor: OWNER, deviceId: "mac-1" }, note: "no longer theirs" },
    { as: null, call: "writerSupport:pending", kind: "query", args: { actor: OTHER, deviceId: "mac-1", kinds: KINDS }, wait: 600_000, note: "ten minutes on: expired" },
    { as: null, call: "writerSupport:claim", args: { actor: OTHER, deviceId: "mac-1", commandId: "cmd-3" }, note: "expired" },
    { as: null, call: "writerSupport:history", kind: "query", args: { actor: OPERATOR, deviceId: "mac-1" }, note: "an admin: every command, newest first" },
    { as: null, call: "writerSupport:history", kind: "query", args: { actor: OPERATOR, deviceId: "mac-9" } },
    { as: null, call: "writerSupport:history", kind: "query", args: { actor: ANYONE, deviceId: "mac-1" } },
    { as: null, call: "writerSupport:devices", kind: "query", args: { actor: OPERATOR } },
  ],
});
