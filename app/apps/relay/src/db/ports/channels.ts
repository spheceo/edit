import { forbidden } from "../access";
import { channelGrant } from "../channel-grants";
import { PortError, type Port, type PortCaller, type PortCtx } from "../port-kit";
import { read, transact, type Doc, type Tx } from "../tx";
import { callerArg, creatorFields, keptCreator, parse, shownCreator, v, type Caller, type Creator } from "../validate";
import { SCRIPTS_TABLE } from "../../script_names";

/**
 * Channels on D1 (accounts' convex/channels.ts and channelFields.ts, D1_REWRITE.md step 3, "channels and groups"):
 * the team's YouTube channels, each a row by its key, with its lanes and how its videos are made. Every function is
 * Convex's, line for line, on a `Tx` (tx.ts): the same checks in the same order, the same refusals, the same answers,
 * and every write of one call in one guarded batch, the change log's entries with it.
 *
 * - `listChannels`, `getChannel`: as the caller may see each one (in full; by its label alone, masked; not at all),
 *   with the grants they hold now beside those their token carries (`withHeldGrants`, accounts.ts
 *   `heldChannelGrants`, read from `accountPeople` in the same database).
 * - `saveChannel`, `addPlaceholder`: a channel added grants its adder (a teacher who isn't an admin) the channel in
 *   full in the same transaction (accounts.ts `grantAdder`: their `accountPeople` row and an `accountAudit` entry), so
 *   a token issued after it (accounts' token issuance reads the live `channels` rows) carries it; added again, the
 *   same row read again.
 * - `linkChannel`, `setChannel`, `archiveChannel`: one row by its key, its fields as Convex patched them (left out: as
 *   it was; null: unset).
 * - `rekey`, `remapKeys` (internal: run by an admin, `/v1/admin/run`, as `npx convex run` ran them): a channel's key
 *   moved everywhere it's named, the library's lanes, projects, ideas, thumbnails, scripts and grants.
 *
 * channelFields.ts is its validators, here as `narration`, `style`, `youtube`, `watermarkUpload`, `watermarkLook`
 * and `trello`.
 */

export const LANES = ["ideas", "thumbnails", "script", "edit"] as const;
export type Lane = (typeof LANES)[number];
const TRELLO_ID = /^[a-f0-9]{24}$/;
export const CHANNEL_KEY = /^[a-z0-9](?:[a-z0-9-]{0,25}[a-z0-9])?$/;
const YOUTUBE_ID = /^UC[A-Za-z0-9_-]{22}$/;
const DRIVE_ID = /^[A-Za-z0-9_-]{10,200}$/;
const SHA256 = /^[0-9a-f]{64}$/;
const LOOK_RANGE = { opacity: [0.02, 1], size: [0.03, 0.5], speed: [0, 0.5] } as const;
const LIMIT = 500;
/** Whether a key is the meaningless kind (channels made before Nov 15 had their handle). */
export const MEANINGLESS = /^ch-[0-9a-f]{10}$/;

const fail = (message: string) => new PortError({ code: "invalid", message });

// ---------------------------------------------------------------- channelFields.ts

export const narration = v.union(v.object({ kind: v.literal("voice"), id: v.string(), name: v.string() }), v.object({ kind: v.literal("recorded") }));
export const style = v.union(v.literal("bodycam"), v.literal("interrogation"), v.literal("courtroom"), v.literal("shorts"));
export const youtube = v.object({
  youtubeId: v.string(),
  handle: v.optional(v.string()),
  title: v.string(),
  description: v.string(),
  avatar: v.optional(v.string()),
  banner: v.optional(v.string()),
  uploads: v.optional(v.string()),
  subscribers: v.optional(v.number()),
  videos: v.optional(v.number()),
  views: v.optional(v.number()),
  country: v.optional(v.string()),
  publishedAt: v.optional(v.string()),
});
export const watermarkUpload = v.object({ sha256: v.string(), ext: v.union(v.literal("png"), v.literal("jpg"), v.literal("webp")) });
export const watermarkLook = v.object({ opacity: v.number(), size: v.number(), speed: v.number(), motion: v.boolean() });
export const trello = v.object({ boardId: v.string(), name: v.string(), url: v.string(), lanes: v.array(v.object({ id: v.string(), name: v.string() })) });
export const lanesArg = v.object({ ideas: v.optional(v.string()), thumbnails: v.optional(v.string()), script: v.optional(v.string()), edit: v.optional(v.string()) });

type YouTube = { youtubeId: string; handle?: string; title: string; description: string } & Record<string, unknown>;
type Lanes = Partial<Record<Lane, string>>;

// ---------------------------------------------------------------- who sees what

function needTeacher(caller: Caller) {
  if (caller && !(caller.admin || caller.perms.includes("agent.teach"))) throw forbidden("Only a teacher adds a channel or changes one: an admin can make you one at accounts.spheceo.com.");
}

function labelOf(row: Doc, order: Doc[]): string {
  const label = row.label as string | undefined;
  if (label !== undefined && label.trim() !== "") return label;
  return `Channel ${order.findIndex((one) => one._id === row._id) + 1}`;
}

/** How `caller` may see a channel: in full, by its label alone, or not at all (no caller: Edit's own calls, in full). */
export function accessOf(caller: Caller, key: string): "full" | "label" | null {
  if (caller === undefined || caller.admin) return "full";
  if (caller.perms.includes(`channel.${key}.label`)) return "label";
  if (caller.perms.includes(`channel.${key}`)) return "full";
  return null;
}

// accounts.ts: a person's channel grants, and the one their adding a channel gives them.
const ADMIN = "accounts:admin";
const CHANNEL_APP = "edit";
const isAdmin = (person: Doc) => (person.perms as string[]).includes(ADMIN);

/** Keep per-type restrictions with the channel on a rekey or bulk remap. */
function remapGrant(perm: string, moved: (key: string) => string | undefined) {
  const grant = perm.startsWith("edit:") && channelGrant(perm.slice(5));
  if (!grant) return perm;
  const key = moved(grant.key);
  if (key === undefined) return perm;
  return grant.own ? `edit:own.${key}.${grant.own}` : `edit:channel.${key}${grant.label ? ".label" : ""}`;
}

/** accounts.ts `heldChannelGrants`: the channel grants someone holds now, none for an admin. */
async function heldChannelGrants(tx: Tx, sub: string): Promise<string[]> {
  const person = await tx.get("accountPeople", sub);
  if (person === null || isAdmin(person)) return [];
  const prefix = `${CHANNEL_APP}:`;
  return (person.perms as string[]).filter((perm) => perm.startsWith(prefix) && channelGrant(perm.slice(prefix.length))?.own === null).map((perm) => perm.slice(prefix.length));
}

/** accounts.ts `grantAdder`: whoever adds a channel given it in full, kept and logged as an admin's grant is. */
async function grantAdder(tx: Tx, sub: string, key: string, title: string) {
  const person = await tx.get("accountPeople", sub);
  if (person === null || isAdmin(person)) return;
  const perms = person.perms as string[];
  const grant = `${CHANNEL_APP}:channel.${key}`;
  if (perms.includes(grant) || perms.includes(`${grant}.label`)) return;
  await tx.patch("accountPeople", person._id, { perms: [...perms, grant].sort() });
  await tx.insert("accountAudit", {
    at: tx.ctx.now(),
    by: person._id,
    byEmail: person.email,
    action: "perms.set",
    personId: person._id,
    email: person.email,
    detail: { added: [grant], removed: [], ended: 0, channels: { [key]: title }, why: "added the channel in Edit" },
  });
}

/** `caller` with the channel grants they hold now as well as those their token carries; label only still wins. */
export async function withHeldGrants(tx: Tx, caller: Caller): Promise<Caller> {
  if (caller === undefined || caller.admin) return caller;
  const held = await heldChannelGrants(tx, caller.sub);
  return held.length === 0 ? caller : { ...caller, perms: [...caller.perms, ...held] };
}

const LANE_PLACE = /^([a-z0-9][a-z0-9-]*)--(ideas|thumbnails|script|edit)$/;

/**
 * Whether `caller` may read and keep teaching in a library place: a channel lane's, who sees that channel; a group's,
 * who sees one of its channels; a lane of no channel or group, admins alone (and a meaningless key by its grant);
 * a place that's no lane, anyone.
 */
export async function placeAccess(tx: Tx, given: Caller): Promise<(place: string) => boolean> {
  if (given === undefined || given.admin) return () => true;
  const caller = await withHeldGrants(tx, given);
  const rows = await tx.query("channels", { take: LIMIT });
  const known = new Map<string, boolean>();
  return (place) => {
    const owner = LANE_PLACE.exec(place)?.[1];
    if (owner === undefined) return true;
    let answer = known.get(owner);
    if (answer === undefined) {
      const channel = rows.find((row) => row.key === owner);
      const members = channel !== undefined ? [channel] : rows.filter((row) => row.group === owner);
      answer = members.length === 0 ? accessOf(caller, owner) !== null && MEANINGLESS.test(owner) : members.some((row) => accessOf(caller, row.key as string) !== null);
      known.set(owner, answer);
    }
    return answer;
  };
}

function already(row: Doc, caller: Caller) {
  if (accessOf(caller, row.key as string) !== "full") return forbidden("That YouTube channel is in Edit already, but isn't shown to your account: an admin can give it to you at accounts.spheceo.com.");
  return fail(`That YouTube channel is in Edit already, as ${row.title as string}${row.archived === true ? " (put away): add it again to bring it back" : ""}.`);
}

const lanesOf = (row: Doc) => (row.lanes ?? {}) as Lanes;

const shown = (row: Doc) => ({
  key: row.key,
  youtubeId: row.youtubeId ?? null,
  handle: row.handle ?? null,
  title: row.title,
  description: row.description,
  avatar: row.avatar ?? null,
  banner: row.banner ?? null,
  uploads: row.uploads ?? null,
  subscribers: row.subscribers ?? null,
  videos: row.videos ?? null,
  views: row.views ?? null,
  country: row.country ?? null,
  publishedAt: row.publishedAt ?? null,
  fetchedAt: row.fetchedAt,
  narration: row.narration ?? null,
  style: row.style ?? null,
  compilation: row.compilation ?? false,
  watermark: row.watermark ?? null,
  watermarkUpload: row.watermarkUpload ?? null,
  watermarkLook: row.watermarkLook ?? null,
  trello: row.trello ?? null,
  competitors: row.competitors ?? null,
  lanes: { ideas: lanesOf(row).ideas ?? "", thumbnails: lanesOf(row).thumbnails ?? "", script: lanesOf(row).script ?? "", edit: lanesOf(row).edit ?? "" },
  archived: row.archived === true,
  group: row.group ?? null,
  addedBy: shownCreator(row.addedBy as Creator),
  at: row.at,
  by: shownCreator(row.by as Creator),
});

function masked(row: Doc, label: string) {
  return {
    ...shown(row),
    youtubeId: null,
    handle: null,
    title: label,
    label,
    description: "",
    avatar: null,
    banner: null,
    uploads: null,
    subscribers: null,
    videos: null,
    views: null,
    country: null,
    publishedAt: null,
    fetchedAt: 0,
    watermark: null,
    watermarkUpload: null,
    watermarkLook: null,
    trello: null,
    competitors: null,
    addedBy: null,
    by: null,
    masked: true,
  };
}

async function visible(tx: Tx, rows: Doc[], caller: Caller) {
  const order = (await tx.query("channels", { take: LIMIT })).sort((a, b) => a._creationTime - b._creationTime);
  return rows.flatMap((row) => {
    const access = accessOf(caller, row.key as string);
    if (access === null) return [];
    return [access === "label" ? masked(row, labelOf(row, order)) : { ...shown(row), label: labelOf(row, order), masked: false }];
  });
}

export const channelByKey = (tx: Tx, key: string) => tx.unique("channels", { index: "by_key", eq: { key } });

/** A meaningless key for a new channel (`ch-` and ten hex digits of a random UUID, as `crypto.randomUUID()` gives one). */
async function freshKey(tx: Tx): Promise<string> {
  for (let tries = 0; tries < 20; tries++) {
    const key = `ch-${uuidHex(tx.ctx)}`;
    if ((await channelByKey(tx, key)) === null) return key;
  }
  throw fail("couldn't find a free key for the channel.");
}

/** The first ten hex digits of a random UUID: 16 random bytes, as `crypto.randomUUID()` draws them. */
export function uuidHex(ctx: PortCtx): string {
  return Array.from(ctx.random(16), (byte) => byte.toString(16).padStart(2, "0")).join("").slice(0, 10);
}

const byOf = (actor: Creator | undefined) => keptCreator(actor ?? { sub: "", name: "Edit" });

async function added(tx: Tx, fields: Record<string, unknown>, caller: Caller) {
  const id = await tx.insert("channels", fields);
  if (caller !== undefined && !caller.admin) await grantAdder(tx, caller.sub, fields.key as string, fields.title as string);
  return (await visible(tx, [(await tx.get("channels", id))!], undefined))[0] ?? null;
}

const youtubeRow = (given: YouTube, at: number) => ({
  ...given,
  title: given.title.slice(0, 200),
  description: given.description.slice(0, 5000),
  ...(given.handle !== undefined ? { handle: given.handle.replace(/^@/, "").slice(0, 100) } : {}),
  fetchedAt: at,
});

// ---------------------------------------------------------------- the functions

const listChannels: Port = {
  kind: "query",
  run: (ctx, raw) =>
    read(ctx, async (tx) => {
      const args = parse<{ archived?: boolean; caller: Caller }>({ archived: v.optional(v.boolean()), caller: callerArg }, raw);
      const rows = await tx.query("channels", { take: LIMIT });
      return visible(tx, rows.filter((row) => args.archived === true || row.archived !== true).sort((a, b) => (b.at as number) - (a.at as number)), await withHeldGrants(tx, args.caller));
    }),
};

const getChannel: Port = {
  kind: "query",
  run: (ctx, raw) =>
    read(ctx, async (tx) => {
      const args = parse<{ key: string; caller: Caller }>({ key: v.string(), caller: callerArg }, raw);
      const row = await channelByKey(tx, args.key);
      return row === null ? null : ((await visible(tx, [row], await withHeldGrants(tx, args.caller)))[0] ?? null);
    }),
};

const saveChannel: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ youtube: YouTube; actor?: Creator; caller: Caller }>({ youtube, actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const given = args.youtube;
      if (!YOUTUBE_ID.test(given.youtubeId)) throw fail("youtubeId is a channel's id (UC and 22 more).");
      if (given.title.trim() === "") throw fail("a channel has a title.");
      const by = byOf(args.actor);
      const at = tx.ctx.now();
      const fields = youtubeRow(given, at);
      const had = await tx.unique("channels", { index: "by_youtube", eq: { youtubeId: given.youtubeId } });
      if (had !== null) {
        const caller = await withHeldGrants(tx, args.caller);
        if (accessOf(caller, had.key as string) !== "full") throw already(had, caller);
        await tx.patch("channels", had._id, { ...fields, archived: undefined, at, by });
        return (await visible(tx, [(await tx.get("channels", had._id))!], caller))[0] ?? null;
      }
      return added(tx, { key: await freshKey(tx), ...fields, addedBy: by, at, by }, args.caller);
    });
  },
};

const addPlaceholder: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ title: string; actor?: Creator; caller: Caller }>({ title: v.string(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const title = args.title.trim().slice(0, 200);
      if (title === "") throw fail("a placeholder has a name.");
      const by = byOf(args.actor);
      const at = tx.ctx.now();
      return added(tx, { key: await freshKey(tx), title, description: "", fetchedAt: 0, addedBy: by, at, by }, args.caller);
    });
  },
};

const linkChannel: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; youtube: YouTube; actor?: Creator; caller: Caller }>({ key: v.string(), youtube, actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const given = args.youtube;
      if (!YOUTUBE_ID.test(given.youtubeId)) throw fail("youtubeId is a channel's id (UC and 22 more).");
      if (given.title.trim() === "") throw fail("a channel has a title.");
      const row = await channelByKey(tx, args.key);
      if (row === null) throw fail(`no channel ${args.key}.`);
      const caller = await withHeldGrants(tx, args.caller);
      if (accessOf(caller, row.key as string) !== "full") throw forbidden(`Only someone who sees ${row.key as string} in full links it.`);
      if (row.youtubeId !== undefined) throw fail(`${row.title as string} is linked to its YouTube channel already.`);
      const had = await tx.first("channels", { index: "by_youtube", eq: { youtubeId: given.youtubeId } });
      if (had !== null) throw already(had, caller);
      const at = tx.ctx.now();
      await tx.patch("channels", row._id, { ...youtubeRow(given, at), at, by: byOf(args.actor) });
      return (await visible(tx, [(await tx.get("channels", row._id))!], caller))[0] ?? null;
    });
  },
};

type SetArgs = {
  key: string;
  narration?: { kind: "voice"; id: string; name: string } | { kind: "recorded" };
  style?: string | null;
  compilation?: boolean;
  lanes?: Lanes;
  label?: string;
  watermark?: string | { sha256: string; ext: string } | null;
  watermarkLook?: { opacity: number; size: number; speed: number; motion: boolean } | null;
  trello?: { boardId: string; name: string; url: string; lanes: { id: string; name: string }[] } | null;
  competitors?: string;
  actor?: Creator;
  caller: Caller;
};

const setChannel: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<SetArgs>(
      {
        key: v.string(),
        narration: v.optional(narration),
        style: v.optional(v.union(style, v.null())),
        compilation: v.optional(v.boolean()),
        lanes: v.optional(lanesArg),
        label: v.optional(v.string()),
        watermark: v.optional(v.union(v.string(), watermarkUpload, v.null())),
        watermarkLook: v.optional(v.union(watermarkLook, v.null())),
        trello: v.optional(v.union(trello, v.null())),
        competitors: v.optional(v.string()),
        actor: v.optional(creatorFields),
        caller: callerArg,
      },
      raw,
    );
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const row = await channelByKey(tx, args.key);
      if (row === null) throw fail(`no channel ${args.key}.`);
      const caller = await withHeldGrants(tx, args.caller);
      const access = accessOf(caller, row.key as string);
      if (access === null) throw fail(`no channel ${args.key}.`);
      if ((args.watermark !== undefined || args.watermarkLook !== undefined) && access !== "full") throw forbidden("Only someone who sees this channel in full sets its watermark: an admin can give it to you at accounts.spheceo.com.");
      if (typeof args.watermark === "string" && !DRIVE_ID.test(args.watermark)) throw fail("a watermark is its picture's Drive file id.");
      if (typeof args.watermark === "object" && args.watermark !== null && !SHA256.test(args.watermark.sha256)) throw fail("an uploaded watermark is named by its sha256.");
      if (args.watermarkLook) {
        for (const [name, [low, high]] of Object.entries(LOOK_RANGE)) {
          const value = args.watermarkLook[name as keyof typeof LOOK_RANGE];
          if (!Number.isFinite(value) || value < low || value > high) throw fail(`a watermark's ${name} is between ${low} and ${high}.`);
        }
      }
      if (args.narration?.kind === "voice" && (args.narration.id.trim() === "" || args.narration.id.length > 100)) throw fail("a voice is its ElevenLabs id.");
      const given = args.lanes ?? {};
      for (const lane of LANES) if ((given[lane] ?? "").length > 4000) throw fail(`keep the ${lane} lane's description to 4,000 characters.`);
      const nextLanes: Lanes = { ...lanesOf(row) };
      for (const lane of LANES) if (given[lane] !== undefined) nextLanes[lane] = given[lane]!.trim();
      if (args.label !== undefined && args.label.trim().length > 60) throw fail("keep a label to 60 characters.");
      if ((args.trello !== undefined || args.competitors !== undefined) && access !== "full") throw forbidden("Only someone who sees this channel in full sets its Trello board and competitors: an admin can give it to you at accounts.spheceo.com.");
      if (args.trello) {
        if (!TRELLO_ID.test(args.trello.boardId) || !args.trello.url.startsWith("https://trello.com/b/") || args.trello.name.length > 200) throw fail("a Trello board is its id, its trello.com/b/ link and its name.");
        if (args.trello.lanes.length > 20 || args.trello.lanes.some((lane) => !TRELLO_ID.test(lane.id) || lane.name.length > 200)) throw fail("a board's lanes are its lists' ids and names.");
      }
      if (args.competitors !== undefined && args.competitors.length > 50_000) throw fail("keep the competitors to 50,000 characters.");
      await tx.patch("channels", row._id, {
        ...(args.label !== undefined ? { label: args.label.trim() === "" ? undefined : args.label.trim() } : {}),
        ...(args.narration !== undefined ? { narration: args.narration.kind === "voice" ? { kind: "voice" as const, id: args.narration.id.trim(), name: args.narration.name.slice(0, 200) } : args.narration } : {}),
        ...(args.style !== undefined ? { style: args.style ?? undefined } : {}),
        ...(args.compilation !== undefined ? { compilation: args.compilation } : {}),
        ...(args.watermark !== undefined ? { watermark: typeof args.watermark === "string" ? args.watermark : undefined, watermarkUpload: typeof args.watermark === "object" && args.watermark !== null ? args.watermark : undefined } : {}),
        ...(args.watermarkLook !== undefined ? { watermarkLook: args.watermarkLook ?? undefined } : {}),
        ...(args.trello !== undefined ? { trello: args.trello ?? undefined } : {}),
        ...(args.competitors !== undefined ? { competitors: args.competitors.trim() === "" ? undefined : args.competitors.trim() } : {}),
        lanes: nextLanes,
        at: tx.ctx.now(),
        by: byOf(args.actor),
      });
      return (await visible(tx, [(await tx.get("channels", row._id))!], caller))[0] ?? null;
    });
  },
};

const archiveChannel: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; archived: boolean; actor?: Creator; caller: Caller }>({ key: v.string(), archived: v.boolean(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      if (args.archived) needTeacher(args.caller);
      const row = await channelByKey(tx, args.key);
      if (row === null) throw fail(`no channel ${args.key}.`);
      const access = accessOf(await withHeldGrants(tx, args.caller), row.key as string);
      if (access === null) throw fail(`no channel ${args.key}.`);
      if (!args.archived && access !== "full") throw forbidden("Only someone who sees this channel in full brings it back: an admin can give it to you at accounts.spheceo.com.");
      await tx.patch("channels", row._id, { archived: args.archived ? true : undefined, at: tx.ctx.now(), by: byOf(args.actor) });
      return { key: args.key, archived: args.archived };
    });
  },
};

// ---------------------------------------------------------------- internal: an admin's, never Edit's

/** `scriptChanged` (ports/scripts.ts): what every write to a script's row adds. */
const scriptChanged = (tx: Tx) => ({ changedAt: tx.ctx.now() });

const rekey: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ from: string }>({ from: v.string() }, raw);
    return transact(ctx, async (tx) => {
      const row = await channelByKey(tx, args.from);
      if (row === null) throw fail(`no channel ${args.from}.`);
      if (MEANINGLESS.test(row.key as string)) return { from: args.from, to: row.key, already: true };
      const to = await freshKey(tx);
      const counts = { library: 0, versions: 0, projects: 0, ideas: 0, thumbnails: 0, scripts: 0, grants: 0 };
      await tx.patch("channels", row._id, { key: to });
      const place = `:@${args.from}--`;
      const moved = (key: string) => key.replace(place, `:@${to}--`);
      for (const item of await tx.query("editLibrary", { take: 10_000 }))
        if ((item.key as string).includes(place)) {
          await tx.patch("editLibrary", item._id, { key: moved(item.key as string) });
          counts.library++;
        }
      for (const version of await tx.query("editLibraryVersions", { take: 50_000 }))
        if ((version.key as string).includes(place)) {
          await tx.patch("editLibraryVersions", version._id, { key: moved(version.key as string) });
          counts.versions++;
        }
      const names = (value: unknown) => typeof value === "object" && value !== null && (value as { channel?: unknown }).channel === args.from;
      const renamed = <T>(value: T): T => ({ ...(value as object), channel: to }) as T;
      for (const project of await tx.query("editProjects", { take: 10_000 }))
        if (names(project.summary)) {
          await tx.patch("editProjects", project._id, { summary: renamed(project.summary) });
          counts.projects++;
        }
      for (const idea of await tx.query("ideas", { take: 10_000 }))
        if (names(idea.summary) || names(idea.body)) {
          await tx.patch("ideas", idea._id, { summary: names(idea.summary) ? renamed(idea.summary) : idea.summary, body: names(idea.body) ? renamed(idea.body) : idea.body });
          counts.ideas++;
        }
      for (const thumb of await tx.query("thumbnails", { take: 10_000 }))
        if (names(thumb.summary) || names(thumb.body)) {
          await tx.patch("thumbnails", thumb._id, { summary: names(thumb.summary) ? renamed(thumb.summary) : thumb.summary, body: names(thumb.body) ? renamed(thumb.body) : thumb.body });
          counts.thumbnails++;
        }
      for (const script of await tx.query(SCRIPTS_TABLE, { take: 10_000 }))
        if (names(script.summary)) {
          await tx.patch(SCRIPTS_TABLE, script._id, { summary: renamed(script.summary), ...scriptChanged(tx) });
          counts.scripts++;
        }
      for (const person of await tx.query("accountPeople", { take: 10_000 })) {
        const had = person.perms as string[];
        const perms = had.map((perm) => remapGrant(perm, (key) => key === args.from ? to : undefined));
        if (perms.some((perm, at) => perm !== had[at])) {
          await tx.patch("accountPeople", person._id, { perms });
          counts.grants++;
        }
      }
      return { from: args.from, to, ...counts };
    });
  },
};

const remapKeys: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ pairs: { from: string; to: string }[]; drop?: boolean; dryRun?: boolean }>({ pairs: v.array(v.object({ from: v.string(), to: v.string() })), drop: v.optional(v.boolean()), dryRun: v.optional(v.boolean()) }, raw);
    return transact(ctx, async (tx) => {
      const map = new Map(args.pairs.map((pair) => [pair.from, pair.to]));
      for (const [from, to] of map) if (!CHANNEL_KEY.test(from) || !CHANNEL_KEY.test(to) || from === to) throw fail(`${from} → ${to} isn't a pair of keys.`);
      const write = args.dryRun !== true;
      const counts = { library: 0, versions: 0, projects: 0, ideas: 0, thumbnails: 0, scripts: 0, grants: 0, channels: 0, groups: 0 };
      const placed = (text: string) => {
        const found = /^([a-z]+:@)([a-z0-9-]+)(--[a-z]+\/.*)$/s.exec(text) ?? /^()([a-z0-9-]+)(--[a-z]+)$/.exec(text);
        const to = found === null ? undefined : map.get(found[2]!);
        return found === null || to === undefined ? text : `${found[1]}${to}${found[3]}`;
      };
      const items = await tx.query("editLibrary", { take: 10_000 });
      const taken = new Set(items.map((item) => item.key as string));
      for (const item of items) {
        const key = placed(item.key as string);
        const had = item.niches as string[] | undefined;
        const niches = had?.map(placed);
        if (key === item.key && (niches ?? []).every((one, at) => one === had![at])) continue;
        if (key !== item.key && taken.has(key)) throw fail(`${key} is in the library already: nothing was moved.`);
        if (write) await tx.patch("editLibrary", item._id, { key, ...(niches !== undefined ? { niches } : {}) });
        counts.library++;
      }
      for (const version of await tx.query("editLibraryVersions", { take: 50_000 })) {
        const key = placed(version.key as string);
        const had = version.from as { key: string; n: number } | undefined;
        const from = had === undefined ? undefined : { ...had, key: placed(had.key) };
        if (key === version.key && from?.key === had?.key) continue;
        if (write) await tx.patch("editLibraryVersions", version._id, { key, ...(from !== undefined ? { from } : {}) });
        counts.versions++;
      }
      const moved = (value: unknown) => {
        const channel = typeof value === "object" && value !== null ? (value as { channel?: unknown }).channel : undefined;
        return typeof channel === "string" ? map.get(channel) : undefined;
      };
      const renamed = <T>(value: T): T => {
        const to = moved(value);
        return to === undefined ? value : ({ ...(value as object), channel: to } as T);
      };
      for (const project of await tx.query("editProjects", { take: 10_000 }))
        if (moved(project.summary) !== undefined) {
          if (write) await tx.patch("editProjects", project._id, { summary: renamed(project.summary) });
          counts.projects++;
        }
      for (const idea of await tx.query("ideas", { take: 10_000 }))
        if (moved(idea.summary) !== undefined || moved(idea.body) !== undefined) {
          if (write) await tx.patch("ideas", idea._id, { summary: renamed(idea.summary), body: renamed(idea.body) });
          counts.ideas++;
        }
      for (const thumb of await tx.query("thumbnails", { take: 10_000 }))
        if (moved(thumb.summary) !== undefined || moved(thumb.body) !== undefined) {
          if (write) await tx.patch("thumbnails", thumb._id, { summary: renamed(thumb.summary), body: renamed(thumb.body) });
          counts.thumbnails++;
        }
      for (const script of await tx.query(SCRIPTS_TABLE, { take: 10_000 }))
        if (moved(script.summary) !== undefined) {
          if (write) await tx.patch(SCRIPTS_TABLE, script._id, { summary: renamed(script.summary), ...scriptChanged(tx) });
          counts.scripts++;
        }
      for (const person of await tx.query("accountPeople", { take: 10_000 })) {
        const had = person.perms as string[];
        const perms = had.map((perm) => remapGrant(perm, (key) => map.get(key)));
        if (perms.some((perm, at) => perm !== had[at])) {
          if (write) await tx.patch("accountPeople", person._id, { perms });
          counts.grants++;
        }
      }
      if (args.drop === true) {
        for (const row of await tx.query("channels", { take: LIMIT })) {
          if (write) await tx.delete("channels", row._id);
          counts.channels++;
        }
        for (const row of await tx.query("channelGroups", { take: LIMIT })) {
          if (write) await tx.delete("channelGroups", row._id);
          counts.groups++;
        }
      }
      return { dryRun: !write, ...counts };
    });
  },
};

export const channelPorts: [string, Port][] = [
  ["channels:listChannels", listChannels],
  ["channels:getChannel", getChannel],
  ["channels:saveChannel", saveChannel],
  ["channels:addPlaceholder", addPlaceholder],
  ["channels:linkChannel", linkChannel],
  ["channels:setChannel", setChannel],
  ["channels:archiveChannel", archiveChannel],
];

export const channelInternalPorts: [string, Port][] = [
  ["channels:rekey", rekey],
  ["channels:remapKeys", remapKeys],
];

export type { PortCaller };
