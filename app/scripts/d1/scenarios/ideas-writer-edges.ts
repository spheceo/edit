import { ADMIN, CREATOR, DAY, FOIA, INTERROGATION, NOBODY, START, TED, WRITER } from "./cast/people";
import { scenario } from "./runner";

/**
 * The branches the area's own scenarios (ideas.ts, thumbnails.ts,
 * thumbnail-assets.ts, writer.ts) leave out, found reviewing the ports against
 * accounts' convex/ideas.ts, thumbnails.ts and writer.ts: a
 * channel's idea removed or moved off its channel, a channel held in full
 * rather than by its label, a deleted script of another kind saved over (a
 * deleted script is nobody's kind), a restore cleared on a deleted script, a
 * handoff taken back where there was none, a channel's script started and
 * deleted by the channel alone, and `scriptChanges`' window at its edge
 * (a change exactly a minute before `since` is not in it).
 */

const DIR = (id: string) => `writer/scripts/${id}`;
const FULL_TED = { sub: "person-u", admin: false, perms: ["use", "channel.ted"] };
const commit = (scriptId: string, baseRev: number, summary: unknown, holder = "mac") => ({ scriptId, baseRev, title: scriptId, bodyKey: `${DIR(scriptId)}/s.${baseRev + 1}.json`, bodySize: 1, files: [], summary, holder });

export default scenario({
  name: "ideas-writer-edges",
  tables: ["ideas", "thumbnails", "thumbnailAssets", "writerScripts"],
  start: START,
  seed: {
    ideas: [{ ideaId: "i100-ted", workspace: "interrogation", rev: 1, body: {}, summary: { channel: "ted" }, updatedAt: START - DAY, updatedBy: "Ted" }],
    thumbnails: [{ thumbId: "t100-ted", workspace: "bodycam", rev: 1, body: {}, summary: { channel: "ted" }, updatedAt: START - DAY, updatedBy: "Ted" }],
    writerScripts: [
      { scriptId: "s-dfoia", title: "Gone FOIA", rev: 2, bodyKey: `${DIR("s-dfoia")}/s.json`, bodySize: 1, files: [], summary: { kind: "foia" }, updatedAt: START - 3 * DAY, updatedBy: "mac-fay", deletedAt: START - 3 * DAY, changedAt: START - 3 * DAY },
      { scriptId: "s-darch", title: "Gone archived", rev: 4, bodyKey: `${DIR("s-darch")}/s.json`, bodySize: 1, files: [], summary: { kind: "interrogation" }, updatedAt: START - 2 * DAY, updatedBy: "mac", deletedAt: START - 2 * DAY, archived: { at: START - 2 * DAY, by: "repack", freedBytes: 9 }, restore: { at: START - DAY, by: "Sphe" } },
      { scriptId: "s-edge", title: "At the edge", rev: 1, bodyKey: `${DIR("s-edge")}/s.json`, bodySize: 1, files: [], summary: { kind: "interrogation" }, updatedAt: START - 60_000, updatedBy: "mac", changedAt: START - 60_000 },
      { scriptId: "s-inside", title: "Just inside", rev: 1, bodyKey: `${DIR("s-inside")}/s.json`, bodySize: 1, files: [], summary: { kind: "interrogation" }, updatedAt: START - 59_999, updatedBy: "mac", changedAt: START - 59_999 },
    ],
  },
  steps: [
    // Equal `updatedAt` never happens on a controlled clock (convex-test moves a mutation past the last commit), so lists are of rows made a second apart.
    { as: INTERROGATION, call: "ideas:list", kind: "query", note: "the seed alone" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i200-a", workspace: "interrogation", baseRev: 0, body: {}, summary: { title: "A" }, by: "Ivy", actor: CREATOR } },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i300-b", workspace: "interrogation", baseRev: 0, body: {}, summary: { title: "B" }, by: "Ivy" } },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i400-c", workspace: "interrogation", baseRev: 0, body: {}, summary: { title: "C" }, by: "Ivy" } },
    { as: INTERROGATION, call: "ideas:list", kind: "query", note: "newest change first" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t200-a", baseRev: 0, body: {}, summary: {}, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t300-b", baseRev: 0, body: {}, summary: {}, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:list", kind: "query", note: "newest change first" },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a200-b", body: { name: "B" }, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:putAsset", args: { assetId: "a100-a", body: { name: "A" }, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:listAssets", kind: "query", note: "oldest made first" },
    // A channel's idea and thumbnail: the channel alone, in full or by its label.
    { as: FULL_TED, call: "ideas:get", kind: "query", args: { ideaId: "i100-ted" }, note: "the channel in full" },
    { as: FULL_TED, call: "ideas:list", kind: "query" },
    { as: TED, call: "ideas:commit", args: { ideaId: "i100-ted", workspace: "bodycam", baseRev: 1, body: { t: 2 }, summary: { channel: "zed" }, by: "Ted" }, note: "onto a channel not theirs" },
    { as: TED, call: "ideas:commit", args: { ideaId: "i100-ted", workspace: "bodycam", baseRev: 1, body: { t: 2 }, summary: { channel: "ted" }, by: "Ted" }, note: "a workspace not theirs, but the channel's" },
    { as: INTERROGATION, call: "ideas:remove", args: { ideaId: "i100-ted", by: "Ivy" }, note: "a channel's not given" },
    { as: TED, call: "ideas:remove", args: { ideaId: "i100-ted", by: "Ted" } },
    { as: TED, call: "ideas:remove", args: { ideaId: "i200-a", by: "Ted" }, note: "not a channel's" },
    { as: FULL_TED, call: "thumbnails:commit", args: { thumbId: "t100-ted", baseRev: 1, body: { t: 2 }, summary: { channel: "ted" }, by: "Ted" }, note: "bodycam's workspace kept, by the channel" },
    { as: FULL_TED, call: "thumbnails:remove", args: { thumbId: "t100-ted", by: "Ted" } },
    { as: ADMIN, call: "thumbnails:get", kind: "query", args: { thumbId: "t100-ted" }, note: "deleted" },
    // Scripts.
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START }, note: "a change exactly a minute back is out, one inside is in" },
    { as: WRITER, call: "writer:commitScript", args: commit("s-dfoia", 2, { kind: "interrogation" }, "mac-ivy"), note: "a deleted script of another kind: nobody's" },
    { as: FOIA, call: "writer:commitScript", args: commit("s-dfoia", 3, { kind: "foia" }, "mac-fay"), note: "back, and interrogation's now" },
    { as: NOBODY, call: "writer:clearRestore", args: { scriptId: "s-darch" } },
    { as: WRITER, call: "writer:clearRestore", args: { scriptId: "s-darch" }, note: "a deleted script: cleared all the same" },
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-edge", ready: false, by: "Ivy" }, note: "no mark to take back" },
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-darch", ready: false, by: "Ivy" }, note: "deleted" },
    { as: TED, call: "writer:commitScript", args: commit("s-ted", 0, { kind: "foia", channel: "ted" }, "mac-ted"), note: "a channel's script started by the channel alone" },
    { as: NOBODY, call: "writer:commitScript", args: commit("s-zed", 0, { kind: "interrogation", channel: "zed" }), note: "a channel not theirs" },
    { as: TED, call: "writer:commitScript", args: commit("s-tedx", 0, { kind: "interrogation" }, "mac-ted"), note: "not a channel's: needs a kind" },
    { as: FULL_TED, call: "writer:getScript", kind: "query", args: { scriptId: "s-ted" } },
    { as: WRITER, call: "writer:getScript", kind: "query", args: { scriptId: "s-ted" }, note: "a channel's not given" },
    { as: WRITER, call: "writer:deleteScript", args: { scriptId: "s-ted", holder: "mac" }, note: "a channel's not given" },
    { as: FULL_TED, call: "writer:deleteScript", args: { scriptId: "s-ted", holder: "mac-ted" } },
    { as: WRITER, call: "writer:commitScript", args: commit("s-n1", 0, { kind: "interrogation" }) },
    { as: WRITER, call: "writer:commitScript", args: commit("s-n2", 0, { kind: "interrogation" }) },
    { as: null, call: "writer:listScripts", kind: "query", note: "newest change first" },
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START + 60_000 } },
  ],
});
