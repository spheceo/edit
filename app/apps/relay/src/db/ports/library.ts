import { forbidden, needProject } from "../access";
import { fail, type Port } from "../port-kit";
import { read, transact, type Doc, type Tx } from "../tx";
import { callerArg, creatorFields, keptCreator, parse, shownCreator, v, type Caller, type Creator } from "../validate";
import { placeAccess } from "./channels";

/**
 * Edit V2's library on D1 (accounts' convex/edit.ts, "V2's cloud (the library)", D1_REWRITE.md step 3): a project's
 * coded effects, the templates, sounds and fonts, the agent's skills and the niches, each an item (`editLibrary`, by
 * its key) with numbered versions (`editLibraryVersions`, by key and number) that never change once saved, `current`
 * the one in use and `latest` the newest. Every function is Convex's, line for line, on a `Tx` (tx.ts): the same
 * checks in the same order, refusals and answers, every write of one call in one guarded batch with its change log.
 *
 * - `listLibrary`, `libraryVersions`, `libraryVersionsSince`, `libraryVersion`: reads, a channel lane's or a group's
 *   only for who sees the channel (channels.ts `placeAccess`), a project's effects only for who may open it.
 * - `saveLibraryVersion` (edit.ts:1056): the next number, never over another; `latest`, when given, refuses a save
 *   behind a newer one (`conflict`); a `source` equal to the newest's makes nothing (`made: false`), noting the
 *   project on it when it had none; `keep` (a proposal) moves `latest`, not `current`; saved again, an item put away
 *   is back. Creating an item and adding a version to one are each their own path, as in Convex.
 * - `setLibraryCurrent`, `archiveLibrary`: one item by its key.
 * - `setGlobalSkill`, `setSkill`, `setLibraryNiches`, `clearLibrary` (the library reset): internal, run by an admin
 *   (`/v1/admin/run`), as `npx convex run` ran them; never Edit's.
 */

const LIBRARY_KEY = /^(effect:[A-Za-z0-9_-]{1,120}\/[a-z0-9][a-z0-9-]{0,39}|(template|sound|skill|font):(@[a-z0-9][a-z0-9-]{0,39}\/)?[a-z0-9][a-z0-9-]{0,59}|niche:[a-z0-9][a-z0-9-]{0,39})$/;
const NICHE = /^[a-z0-9][a-z0-9-]{0,39}$/;
const ownNicheOf = (key: string) => /^[a-z]+:@([a-z0-9][a-z0-9-]{0,39})\//.exec(key)?.[1];
const GLOBAL_SKILL = "skill:global";
export const libraryKind = v.union(v.literal("effect"), v.literal("template"), v.literal("sound"), v.literal("skill"), v.literal("font"), v.literal("niche"));
export const LIBRARY_LIMIT = 2000;
const libraryFile = v.object({ path: v.string(), sha256: v.string(), size: v.number() });

type Kind = "effect" | "template" | "sound" | "skill" | "font" | "niche";

function libraryKey(key: string) {
  if (!LIBRARY_KEY.test(key)) throw fail("invalid", "key must be effect:<project>/<name>, template:<name>, sound:<name>, skill:<name> or font:<name> (any of the last four as <kind>:@<niche>/<name>, a niche's own), or niche:<key>.");
  return key;
}

const kindOf = (key: string) => key.slice(0, key.indexOf(":")) as Kind;
const projectOfKey = (key: string) => (kindOf(key) === "effect" ? key.slice("effect:".length, key.indexOf("/")) : undefined);

const PLACE_UNAVAILABLE = "This channel's teaching isn't available to your account: an admin can give you the channel at accounts.spheceo.com.";

async function needPlace(tx: Tx, caller: Caller, key: string) {
  const place = ownNicheOf(key);
  if (caller && place !== undefined && !(await placeAccess(tx, caller))(place)) throw forbidden(PLACE_UNAVAILABLE);
}

async function needLibraryWrite(tx: Tx, caller: Caller, key: string) {
  if (!caller) return;
  const project = projectOfKey(key);
  if (project !== undefined) return needProject(tx, caller, project);
  if (!(caller.admin || caller.perms.includes("agent.teach"))) throw forbidden("Only a teacher changes the templates, the sounds, the fonts, the agent's skills and the niches: an admin can make you one at accounts.spheceo.com.");
  await needPlace(tx, caller, key);
}

async function needLibraryRead(tx: Tx, caller: Caller, key: string) {
  const project = projectOfKey(key);
  if (caller && project !== undefined) return needProject(tx, caller, project);
  await needPlace(tx, caller, key);
}

export const libraryRow = (tx: Tx, key: string) => tx.unique("editLibrary", { index: "by_key", eq: { key } });
const libraryVersionRow = (tx: Tx, key: string, n: number) => tx.unique("editLibraryVersions", { index: "by_key_n", eq: { key, n } });

const shownItem = (row: Doc) => ({
  key: row.key,
  kind: row.kind,
  projectId: row.projectId ?? null,
  name: row.name,
  current: row.current,
  latest: row.latest,
  note: row.note ?? null,
  brief: row.brief ?? null,
  category: row.category ?? null,
  archived: row.archived === true,
  niches: row.niches ?? null,
  project: row.project ?? null,
  at: row.at,
  by: shownCreator(row.by as Creator),
});

const shownVersion = (row: Doc, withText: boolean) => ({
  key: row.key,
  n: row.n,
  files: row.files ?? null,
  ...(withText ? { text: row.text ?? null } : {}),
  reason: row.reason ?? null,
  from: row.from ?? null,
  source: row.source ?? null,
  project: row.project ?? null,
  at: row.at,
  by: shownCreator(row.by as Creator),
});

const ownedKey = (key: string) => /^[a-z]+:@/.test(key);
const edit = (): Creator => ({ sub: "", name: "Edit" });

// ---------------------------------------------------------------- the reads

const listLibrary: Port = {
  kind: "query",
  run: (ctx, raw) =>
    read(ctx, async (tx) => {
      const args = parse<{ kind?: Kind; projectId?: string; archived?: boolean; owned?: boolean; caller: Caller }>({ kind: v.optional(libraryKind), projectId: v.optional(v.string()), archived: v.optional(v.boolean()), owned: v.optional(v.boolean()), caller: callerArg }, raw);
      if (args.projectId !== undefined) {
        if (args.caller) await needProject(tx, args.caller, args.projectId);
        const rows = await tx.query("editLibrary", { index: "by_project", eq: { projectId: args.projectId }, take: LIBRARY_LIMIT });
        return rows.filter((row) => args.archived === true || row.archived !== true).map(shownItem);
      }
      if (args.kind === undefined || args.kind === "effect") throw fail("invalid", "list a kind (template, sound, skill, font or niche), or a project's effects.");
      const rows = await tx.query("editLibrary", { index: "by_kind", eq: { kind: args.kind }, take: LIBRARY_LIMIT });
      const may = args.owned === true ? await placeAccess(tx, args.caller) : null;
      return rows
        .filter((row) => args.archived === true || row.archived !== true)
        .filter((row) => !ownedKey(row.key as string) || (may !== null && may(ownNicheOf(row.key as string) ?? "")))
        .map(shownItem);
    }),
};

const libraryVersions: Port = {
  kind: "query",
  run: (ctx, raw) =>
    read(ctx, async (tx) => {
      const args = parse<{ key: string; text?: boolean; caller: Caller }>({ key: v.string(), text: v.optional(v.boolean()), caller: callerArg }, raw);
      const key = libraryKey(args.key);
      await needLibraryRead(tx, args.caller, key);
      const rows = await tx.query("editLibraryVersions", { index: "by_key_n", eq: { key }, desc: true, take: LIBRARY_LIMIT });
      return rows.map((row) => shownVersion(row, args.text === true));
    }),
};

const libraryVersionsSince: Port = {
  kind: "query",
  run: (ctx, raw) =>
    read(ctx, async (tx) => {
      const args = parse<{ key: string; after: number; text?: boolean; caller: Caller }>({ key: v.string(), after: v.number(), text: v.optional(v.boolean()), caller: callerArg }, raw);
      const key = libraryKey(args.key);
      await needLibraryRead(tx, args.caller, key);
      const rows = await tx.query("editLibraryVersions", { index: "by_key_n", eq: { key }, gt: ["n", args.after], desc: true, take: LIBRARY_LIMIT });
      return rows.map((row) => shownVersion(row, args.text === true));
    }),
};

const libraryVersion: Port = {
  kind: "query",
  run: (ctx, raw) =>
    read(ctx, async (tx) => {
      const args = parse<{ key: string; n?: number; caller: Caller }>({ key: v.string(), n: v.optional(v.number()), caller: callerArg }, raw);
      const key = libraryKey(args.key);
      await needLibraryRead(tx, args.caller, key);
      const item = await libraryRow(tx, key);
      if (item === null) return null;
      const row = await libraryVersionRow(tx, key, args.n ?? (item.current as number));
      return row === null ? null : { item: shownItem(item), version: shownVersion(row, true) };
    }),
};

// ---------------------------------------------------------------- the writes

type SaveArgs = {
  key: string;
  name: string;
  files?: { path: string; sha256: string; size: number }[];
  text?: string;
  reason?: string;
  from?: { key: string; n: number };
  source?: string;
  note?: string;
  brief?: string;
  category?: string;
  niches?: string[];
  latest?: number;
  keep?: boolean;
  project?: { id: string; name: string };
  actor?: Creator;
  caller: Caller;
};

const saveLibraryVersion: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<SaveArgs>(
      {
        key: v.string(),
        name: v.string(),
        files: v.optional(v.array(libraryFile)),
        text: v.optional(v.string()),
        reason: v.optional(v.string()),
        from: v.optional(v.object({ key: v.string(), n: v.number() })),
        source: v.optional(v.string()),
        note: v.optional(v.string()),
        brief: v.optional(v.string()),
        category: v.optional(v.string()),
        niches: v.optional(v.array(v.string())),
        latest: v.optional(v.number()),
        keep: v.optional(v.boolean()),
        project: v.optional(v.object({ id: v.string(), name: v.string() })),
        actor: v.optional(creatorFields),
        caller: callerArg,
      },
      raw,
    );
    return transact(ctx, async (tx) => {
      const key = libraryKey(args.key);
      if (key === GLOBAL_SKILL) throw forbidden("The global skill is Edit's own: it's changed only where Edit is made.");
      if (args.project !== undefined && (args.project.id.length > 80 || args.project.name.length > 200)) throw fail("invalid", "a project is its id (at most 80 characters) and name (at most 200).");
      await needLibraryWrite(tx, args.caller, key);
      const kind = kindOf(key);
      const textual = kind === "skill" || kind === "niche";
      if (textual ? args.text === undefined : args.files === undefined) throw fail("invalid", textual ? "a skill's or a niche's version is its text." : "an effect's or a template's version is its files.");
      if (args.niches !== undefined && (args.niches.length > 40 || args.niches.some((niche) => !NICHE.test(niche)))) throw fail("invalid", "niches are niche keys (lower-case letters, digits and hyphens), at most 40.");
      if (args.niches !== undefined && (kind === "effect" || kind === "niche") && args.niches.length > 0) throw fail("invalid", "a project's effect and a niche aren't kept by niche.");
      const by = keptCreator(args.actor ?? edit());
      const at = tx.ctx.now();
      const item = await libraryRow(tx, key);
      if (item !== null && args.latest !== undefined && args.latest !== item.latest) throw fail("conflict", `${key} has a newer version (${item.latest as number}) than ${args.latest}.`);
      if (item !== null && args.source !== undefined) {
        const newest = await libraryVersionRow(tx, key, item.latest as number);
        if (newest !== null && newest.source === args.source) {
          if (args.project !== undefined && newest.project === undefined) {
            await tx.patch("editLibraryVersions", newest._id, { project: args.project });
            if (item.project === undefined) await tx.patch("editLibrary", item._id, { project: args.project });
          }
          return { key, n: item.latest, current: item.current, made: false };
        }
      }
      const n = ((item?.latest as number | undefined) ?? 0) + 1;
      await tx.insert("editLibraryVersions", {
        key,
        n,
        ...(args.files !== undefined ? { files: args.files } : {}),
        ...(args.text !== undefined ? { text: args.text } : {}),
        ...(args.reason !== undefined ? { reason: args.reason } : {}),
        ...(args.from !== undefined ? { from: args.from } : {}),
        ...(args.source !== undefined ? { source: args.source } : {}),
        ...(args.project !== undefined ? { project: args.project } : {}),
        at,
        by,
      });
      const current = args.keep === true && item !== null ? item.current : n;
      const projectId = projectOfKey(key);
      const kept = (field: "note" | "brief" | "category") => (args[field] !== undefined ? { [field]: args[field] } : item?.[field] !== undefined ? { [field]: item[field] } : {});
      const own = ownNicheOf(key);
      const given = own !== undefined ? [own] : args.niches !== undefined ? [...new Set(args.niches)].sort() : (item?.niches as string[] | undefined);
      const niches = given !== undefined && given.length > 0 ? { niches: given } : {};
      const fields = { key, kind, ...(projectId !== undefined ? { projectId } : {}), name: args.name, current, latest: n, ...kept("note"), ...kept("brief"), ...kept("category"), ...niches, ...(args.project !== undefined ? { project: args.project } : {}), at, by };
      if (item === null) await tx.insert("editLibrary", fields);
      else await tx.replace("editLibrary", item._id, fields);
      return { key, n, current, made: true };
    });
  },
};

const setLibraryCurrent: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; n: number; actor?: Creator; caller: Caller }>({ key: v.string(), n: v.number(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      const key = libraryKey(args.key);
      await needLibraryWrite(tx, args.caller, key);
      const item = await libraryRow(tx, key);
      if (item === null) throw fail("invalid", `no ${key}.`);
      if ((await libraryVersionRow(tx, key, args.n)) === null) throw fail("invalid", `${key} has no version ${args.n}.`);
      await tx.patch("editLibrary", item._id, { current: args.n, at: tx.ctx.now(), by: keptCreator(args.actor ?? edit()) });
      return { key, current: args.n };
    });
  },
};

const archiveLibrary: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; archived: boolean; actor?: Creator; caller: Caller }>({ key: v.string(), archived: v.boolean(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      const key = libraryKey(args.key);
      if (key === GLOBAL_SKILL) throw forbidden("The global skill can't be put away.");
      await needLibraryWrite(tx, args.caller, key);
      const item = await libraryRow(tx, key);
      if (item === null) throw fail("invalid", `no ${key}.`);
      await tx.patch("editLibrary", item._id, { archived: args.archived ? true : undefined, at: tx.ctx.now(), by: keptCreator(args.actor ?? edit()) });
      return { key, archived: args.archived };
    });
  },
};

// ---------------------------------------------------------------- internal: an admin's, never Edit's

const setGlobalSkill: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ text: string }>({ text: v.string() }, raw);
    return transact(ctx, async (tx) => {
      const item = await libraryRow(tx, GLOBAL_SKILL);
      const n = ((item?.latest as number | undefined) ?? 0) + 1;
      const by = edit();
      const at = tx.ctx.now();
      await tx.insert("editLibraryVersions", { key: GLOBAL_SKILL, n, text: args.text, reason: "Edit's global skill", at, by });
      const fields = { key: GLOBAL_SKILL, kind: "skill", name: "global", current: n, latest: n, at, by };
      if (item === null) await tx.insert("editLibrary", fields);
      else await tx.replace("editLibrary", item._id, fields);
      return { n };
    });
  },
};

const setSkill: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ name: string; text: string; note?: string; reason: string }>({ name: v.string(), text: v.string(), note: v.optional(v.string()), reason: v.string() }, raw);
    return transact(ctx, async (tx) => {
      const key = libraryKey(`skill:${args.name}`);
      if (key === GLOBAL_SKILL) throw forbidden("The global skill is set with setGlobalSkill.");
      const item = await libraryRow(tx, key);
      const n = ((item?.latest as number | undefined) ?? 0) + 1;
      const by = edit();
      const at = tx.ctx.now();
      await tx.insert("editLibraryVersions", { key, n, text: args.text, reason: args.reason, at, by });
      const fields = { key, kind: "skill", name: args.name, current: n, latest: n, ...(args.note !== undefined ? { note: args.note } : {}), at, by };
      if (item === null) await tx.insert("editLibrary", fields);
      else await tx.replace("editLibrary", item._id, fields);
      return { n };
    });
  },
};

const setLibraryNiches: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ keys: string[]; niches: string[] }>({ keys: v.array(v.string()), niches: v.array(v.string()) }, raw);
    return transact(ctx, async (tx) => {
      if (args.niches.some((niche) => !NICHE.test(niche))) throw fail("invalid", "niches are niche keys.");
      const moved: string[] = [];
      for (const key of args.keys) {
        const item = await libraryRow(tx, libraryKey(key));
        if (item === null || ownNicheOf(key) !== undefined || item.kind === "effect" || item.kind === "niche") continue;
        await tx.patch("editLibrary", item._id, { niches: args.niches.length > 0 ? [...new Set(args.niches)].sort() : undefined });
        moved.push(key);
      }
      return { moved };
    });
  },
};

/** The library reset (`clearLibrary`): one kind, or all of it, versions too, but what `keep` names. */
const clearLibrary: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ kind?: Kind; keep?: string[] }>({ kind: v.optional(libraryKind), keep: v.optional(v.array(v.string())) }, raw);
    return transact(ctx, async (tx) => {
      const keep = new Set(args.keep ?? []);
      let removed = 0;
      for (const item of await tx.query("editLibrary", { take: LIBRARY_LIMIT })) {
        if ((args.kind !== undefined && item.kind !== args.kind) || keep.has(item.key as string)) continue;
        for (const version of await tx.query("editLibraryVersions", { index: "by_key_n", eq: { key: item.key }, take: LIBRARY_LIMIT })) await tx.delete("editLibraryVersions", version._id);
        await tx.delete("editLibrary", item._id);
        removed += 1;
      }
      return { removed };
    });
  },
};

export const libraryPorts: [string, Port][] = [
  ["edit:listLibrary", listLibrary],
  ["edit:libraryVersions", libraryVersions],
  ["edit:libraryVersionsSince", libraryVersionsSince],
  ["edit:libraryVersion", libraryVersion],
  ["edit:saveLibraryVersion", saveLibraryVersion],
  ["edit:setLibraryCurrent", setLibraryCurrent],
  ["edit:archiveLibrary", archiveLibrary],
];

export const libraryInternalPorts: [string, Port][] = [
  ["edit:setGlobalSkill", setGlobalSkill],
  ["edit:setSkill", setSkill],
  ["edit:setLibraryNiches", setLibraryNiches],
  ["edit:clearLibrary", clearLibrary],
];
