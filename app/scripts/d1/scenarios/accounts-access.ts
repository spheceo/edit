import { CONVEX_PROBE, D1_PROBE } from "./fixtures/d1-probe";
import { START } from "./fixtures/accounts";
import { scenario, type Step } from "./runner";

/**
 * convex/access.ts against the relay's port of it (apps/relay/src/db/access.ts),
 * every check for a dozen kinds of caller (fixtures/access-probe.ts: every
 * kind of summary, workspace and channel; projects in and out of the cloud, a
 * channel's; scripts plain, a channel's, deleted, missing; ideas by
 * workspace, a channel's, deleted, missing; every Later key and review use).
 */

const project = (projectId: string, summary: unknown) => ({ projectId, name: projectId, rev: 1, body: { $seed: ["_storage", 0] }, bodySize: 1, updatedAt: START - 1000, updatedBy: "person-s", summary });
const script = (scriptId: string, summary: unknown, extra: Record<string, unknown> = {}) => ({ scriptId, title: scriptId, rev: 1, bodyKey: `writer/${scriptId}`, bodySize: 1, files: [], summary, updatedAt: START - 1000, updatedBy: "person-s", ...extra });
const idea = (ideaId: string, workspace: string, summary: unknown, extra: Record<string, unknown> = {}) => ({ ideaId, workspace, rev: 1, body: {}, summary, updatedAt: START - 1000, updatedBy: "person-s", ...extra });

const CALLERS: [string, string[], boolean?][] = [
  ["an admin", [], true],
  ["no permissions", []],
  ["bodycam editor", ["use", "edit.bodycam"]],
  ["subtitler", ["use", "video.subtitles"]],
  ["one channel in full", ["use", "channel.alpha"]],
  ["one channel by its label", ["use", "channel.beta.label"]],
  ["FOIA writer who shares", ["use", "scripts.foia", "review.share"]],
  ["courtroom compilations", ["scripts.courtroom-compilation"]],
  ["bodycam ideas", ["ideas.bodycam"]],
  ["interrogation ideas, edits and shares", ["ideas.interrogation", "edit.interrogation", "review.share"]],
  ["commentary editor", ["edit.commentary", "scripts.commentary"]],
];

export default scenario({
  name: "accounts-access",
  tables: ["editProjects", "writerScripts", "ideas"],
  convexModules: CONVEX_PROBE,
  ports: D1_PROBE,
  seed: {
    _storage: [{ sha256: "x", size: 1n, internalId: "i", key: "edit/projects/body" }],
    editProjects: [project("p-bodycam", { style: "bodycam" }), project("p-subtitled", { style: "courtroom", subtitles: true }), project("p-channel", { channel: "alpha", style: "horror" })],
    writerScripts: [script("s-foia", { kind: "foia" }), script("s-deleted", { kind: "courtroom" }, { deletedAt: START - 500 }), script("s-channel", { channel: "beta" }), script("s-plain", {})],
    ideas: [idea("i-bodycam", "bodycam", {}), idea("i-deleted", "interrogation", {}, { deletedAt: START - 500 }), idea("i-channel", "interrogation", { channel: "alpha" })],
  },
  steps: CALLERS.map(([note, perms, admin]): Step => ({ as: null, call: "probe:check", kind: "query", args: { who: { sub: `person-${note.length}`, admin: admin === true, perms } }, note })),
});
