/**
 * Every access check of convex/access.ts asked of one caller, the same way of
 * Convex's module and of the relay's port of it (apps/relay/src/db/access.ts):
 * the pure checks over every kind of summary, workspace and channel, and the
 * stored ones over projects, scripts, ideas and Later keys. Both modules take
 * their reader first (Convex's `ctx`, a port's `Tx`), so one function asks
 * both. A refusal is its `data`.
 */

type Lib = Record<string, (...args: any[]) => any>;
type Caller = { sub: string; admin: boolean; perms: string[] };

export const SUMMARIES: unknown[] = [
  undefined,
  null,
  {},
  "not an object",
  ["array"],
  { style: "interrogation" },
  { style: "courtroom", subtitles: true },
  { style: "horror", footageOnly: true },
  { style: "nonsense" },
  { subtitles: true },
  { channel: "alpha" },
  { channel: "" },
  { channel: "beta", style: "bodycam" },
  { kind: "foia" },
  { kind: "courtroom", compilation: true },
  { kind: "foia", compilation: true },
  { kind: "interrogation", compilation: true },
  { kind: "commentary" },
  { kind: "" },
  { kind: 7 },
  { sourceKind: "commentary", kind: "foia" },
  { kind: "courtroom", channel: "alpha" },
];

export const WORKSPACES: unknown[] = [undefined, null, "", "interrogation", "bodycam", "horror", 7];
export const PROJECTS = ["p-bodycam", "p-subtitled", "p-channel", "p-missing"];
export const SCRIPTS = ["s-foia", "s-deleted", "s-channel", "s-plain", "s-missing"];
export const LATER = ["edit:p-bodycam", "edit:p-missing", "script:s-foia", "script:s-missing", "idea:i-bodycam", "idea:i-deleted", "idea:i-channel", "idea:i-missing", "card:c1", "nonsense:x", "noColon"];

const outcome = async (run: () => unknown) => {
  try {
    const value = await run();
    return value === undefined ? "ok" : value;
  } catch (error) {
    return (error as { data?: unknown }).data ?? String(error);
  }
};

/** Everything `lib` says of `caller`. */
export async function probe(lib: Lib, db: unknown, caller: Caller) {
  const pure = SUMMARIES.map((summary) => ({
    mayChannelWork: lib.mayChannelWork(caller, summary),
    mayChannelWorkNobody: lib.mayChannelWork(undefined, summary),
    channelOf: lib.channelOf(summary),
    shapeOf: lib.shapeOf(summary),
    mayWork: lib.mayWork(caller, lib.shapeOf(summary)),
    workOf: lib.workOf(summary),
    scriptWork: lib.scriptWork(summary),
    scriptEditStyle: lib.scriptEditStyle(summary),
    mayReadScript: lib.mayReadScript(caller, summary),
    mayWriteScript: lib.mayWriteScript(caller, summary),
    mayDoScriptWork: lib.mayDoScriptWork(caller, summary),
    mayClearRestore: lib.mayClearRestore(caller, summary),
    mayIdeaOf: WORKSPACES.map((workspace) => lib.mayIdeaOf(caller, workspace, summary)),
  }));
  const stored: Record<string, unknown> = {};
  for (const projectId of PROJECTS) {
    stored[`mayOpenProject ${projectId}`] = await lib.mayOpenProject(db, caller, projectId);
    stored[`needProject ${projectId}`] = await outcome(() => lib.needProject(db, caller, projectId));
    stored[`needProject nobody ${projectId}`] = await outcome(() => lib.needProject(db, undefined, projectId));
  }
  for (const scriptId of SCRIPTS) stored[`scriptSummary ${scriptId}`] = (await lib.scriptSummary(db, scriptId)) ?? "(undefined)";
  for (const app of ["edit", "writer"])
    for (const use of ["read", "write", "remove"])
      for (const sourceId of [...PROJECTS, ...SCRIPTS]) {
        stored[`maySource ${app} ${use} ${sourceId}`] = await lib.maySource(db, caller, app, sourceId, use);
        stored[`needSource ${app} ${use} ${sourceId}`] = await outcome(() => lib.needSource(db, caller, app, sourceId, use));
      }
  for (const app of ["edit", "writer"]) {
    const filter = lib.sourceFilter(db, caller, app);
    stored[`sourceFilter ${app}`] = await Promise.all([...PROJECTS, ...SCRIPTS, PROJECTS[0]].map((id) => filter(id)));
  }
  for (const key of LATER) stored[`mayLater ${key}`] = await lib.mayLater(db, caller, key);
  return {
    has: [lib.has(caller, "video.subtitles"), lib.has(caller, "edit.bodycam")],
    holdsChannel: ["alpha", "beta"].map((channel) => lib.holdsChannel(caller, channel)),
    holdsAnyChannel: lib.holdsAnyChannel(caller),
    editsVideo: lib.editsVideo(caller),
    usesFootage: lib.usesFootage(caller),
    writesScripts: lib.writesScripts(caller),
    mayIdeas: lib.mayIdeas(caller),
    needIdeas: await outcome(() => lib.needIdeas(caller)),
    needIdeasNobody: await outcome(() => lib.needIdeas(undefined)),
    mayWorkspace: WORKSPACES.map((workspace) => lib.mayWorkspace(caller, workspace)),
    constants: [lib.PROJECT_UNAVAILABLE, lib.SCRIPT_UNAVAILABLE, lib.NO_FOOTAGE, lib.NO_IDEAS, lib.NOT_THIS_WORKSPACE, lib.THUMBNAIL_UNAVAILABLE, [...(lib.WORKSPACES as unknown as Set<string>)]],
    pure,
    stored,
  };
}
