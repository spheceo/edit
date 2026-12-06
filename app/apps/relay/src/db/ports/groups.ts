import { forbidden } from "../access";
import { PortError, type Port } from "../port-kit";
import { read, transact, type Doc, type Tx } from "../tx";
import { callerArg, creatorFields, keptCreator, parse, shownCreator, v, type Caller, type Creator } from "../validate";
import { accessOf, channelByKey, LANES, lanesArg, uuidHex, withHeldGrants, type Lane } from "./channels";
import { libraryRow, LIBRARY_LIMIT } from "./library";

/**
 * Channel groups on D1 (accounts' convex/groups.ts, D1_REWRITE.md step 3, "channels and groups"): channels that share
 * one style, taught once under the group's key. Every function is Convex's, line for line, on a `Tx` (tx.ts): one
 * call's every write (the group, its channels, the teaching moved or copied with every version) in one guarded batch
 * with its change log, so a group is never half made, half emptied or half folded in.
 *
 * - `listGroups`: a group listed to who sees one of its channels, with only those.
 * - `makeGroup`, `setGroup`, `addChannel`, `removeChannel` (the last one left goes out with it, the group put away),
 *   `archiveGroup`, `moveIntoGroup`: a teacher's, and only for groups whose every channel they see in full.
 * - `followLibrary`: the relay's own (live_channels.ts), never Edit's: a group change made on the deployment that keeps
 *   the channel list, followed in this one's library.
 */

const LIMIT = 500;
const PLACE_KINDS = ["skill", "template", "sound", "font"] as const;

const fail = (message: string) => new PortError({ code: "invalid", message });

const laneKey = (place: string, lane: Lane) => `${place}--${lane}`;
const byOf = (actor: Creator | undefined) => keptCreator(actor ?? { sub: "", name: "Edit" });
type Lanes = Partial<Record<Lane, string>>;

function needTeacher(caller: Caller) {
  if (caller && !(caller.admin || caller.perms.includes("agent.teach"))) throw forbidden("Only a teacher groups channels: an admin can make you one at accounts.spheceo.com.");
}

function needFull(caller: Caller, rows: Doc[]) {
  if (rows.some((row) => accessOf(caller, row.key as string) !== "full")) throw forbidden("Only someone who sees every channel of a group in full changes it.");
}

const groupByKey = (tx: Tx, key: string) => tx.unique("channelGroups", { index: "by_key", eq: { key } });

async function groupOf(tx: Tx, key: string): Promise<Doc> {
  const row = await groupByKey(tx, key);
  if (row === null || row.archived === true) throw fail(`no group ${key}.`);
  return row;
}

async function channelOf(tx: Tx, key: string): Promise<Doc> {
  const row = await channelByKey(tx, key);
  if (row === null || row.archived === true) throw fail(`no channel ${key}.`);
  return row;
}

async function membersOf(tx: Tx, group: string): Promise<Doc[]> {
  return (await tx.query("channels", { take: LIMIT })).filter((row) => row.group === group).sort((a, b) => a._creationTime - b._creationTime);
}

const lanesOf = (row: Doc) => (row.lanes ?? {}) as Lanes;

const shown = (row: Doc, channels: string[]) => ({
  key: row.key,
  lanes: { ideas: lanesOf(row).ideas ?? "", thumbnails: lanesOf(row).thumbnails ?? "", script: lanesOf(row).script ?? "", edit: lanesOf(row).edit ?? "" },
  channels,
  at: row.at,
  by: shownCreator(row.by as Creator),
});

async function freshKey(tx: Tx): Promise<string> {
  for (let tries = 0; tries < 20; tries++) {
    const key = `gr-${uuidHex(tx.ctx)}`;
    if ((await groupByKey(tx, key)) === null) return key;
  }
  throw fail("couldn't find a free key for the group.");
}

// ---------------------------------------------------------------- the library's items of a place

async function itemsOf(tx: Tx, place: string): Promise<Doc[]> {
  const found: Doc[] = [];
  for (const kind of PLACE_KINDS) {
    const rows = await tx.query("editLibrary", { index: "by_kind", eq: { kind }, take: LIBRARY_LIMIT });
    found.push(...rows.filter((row) => (row.key as string).startsWith(`${kind}:@${place}/`)));
  }
  return found;
}

const keyAt = (item: Doc, place: string) => `${item.kind as string}:@${place}/${item.name as string}`;
const versionsOf = (tx: Tx, key: string) => tx.query("editLibraryVersions", { index: "by_key_n", eq: { key }, take: LIBRARY_LIMIT });

async function moveItem(tx: Tx, item: Doc, place: string) {
  const to = keyAt(item, place);
  if ((await libraryRow(tx, to)) !== null) throw fail(`${to} is there already.`);
  for (const version of await versionsOf(tx, item.key as string)) await tx.patch("editLibraryVersions", version._id, { key: to });
  await tx.patch("editLibrary", item._id, { key: to, niches: [place] });
}

async function copyItem(tx: Tx, item: Doc, place: string, reason: string, by: Creator, over = false): Promise<boolean> {
  const kept = (await versionsOf(tx, item.key as string)).find((one) => one.n === item.current);
  if (kept === undefined) return false;
  const to = keyAt(item, place);
  const there = await libraryRow(tx, to);
  if (there !== null && there.archived !== true && !over) return false;
  const n = ((there?.latest as number | undefined) ?? 0) + 1;
  const at = tx.ctx.now();
  await tx.insert("editLibraryVersions", {
    key: to,
    n,
    ...(kept.files !== undefined ? { files: kept.files } : {}),
    ...(kept.text !== undefined ? { text: kept.text } : {}),
    reason,
    from: { key: item.key, n: kept.n },
    ...(kept.source !== undefined ? { source: kept.source } : {}),
    at,
    by,
  });
  const fields = {
    key: to,
    kind: item.kind,
    name: item.name,
    current: n,
    latest: n,
    ...(item.note !== undefined ? { note: item.note } : {}),
    ...(item.brief !== undefined ? { brief: item.brief } : {}),
    ...(item.category !== undefined ? { category: item.category } : {}),
    niches: [place],
    at,
    by,
  };
  if (there === null) await tx.insert("editLibrary", fields);
  else await tx.replace("editLibrary", there._id, fields);
  return true;
}

async function takeOut(tx: Tx, group: Doc, channel: Doc, by: Creator) {
  for (const lane of LANES)
    for (const item of await itemsOf(tx, laneKey(group.key as string, lane)))
      if (item.archived !== true) await copyItem(tx, item, laneKey(channel.key as string, lane), `kept from its group when ${channel.title as string} left it`, by);
  const lanes: Lanes = { ...lanesOf(channel) };
  for (const lane of LANES) {
    const shared = lanesOf(group)[lane]?.trim() ?? "";
    const own = lanes[lane]?.trim() ?? "";
    if (shared !== "") lanes[lane] = (own === "" ? shared : `${shared}\n\n${own}`).slice(0, 4000);
  }
  await tx.patch("channels", channel._id, { group: undefined, lanes, at: tx.ctx.now(), by });
}

// ---------------------------------------------------------------- the functions

const listGroups: Port = {
  kind: "query",
  run: (ctx, raw) =>
    read(ctx, async (tx) => {
      const args = parse<{ archived?: boolean; caller: Caller }>({ archived: v.optional(v.boolean()), caller: callerArg }, raw);
      const caller = await withHeldGrants(tx, args.caller);
      const channels = (await tx.query("channels", { take: LIMIT })).filter((row) => row.group !== undefined && (args.archived === true || row.archived !== true) && accessOf(caller, row.key as string) !== null).sort((a, b) => a._creationTime - b._creationTime);
      const groups = (await tx.query("channelGroups", { take: LIMIT })).filter((row) => row.archived !== true);
      return groups.map((row) => shown(row, channels.filter((one) => one.group === row.key).map((one) => one.key as string))).filter((group) => group.channels.length > 0);
    }),
};

const makeGroup: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ channels: string[]; from: string; actor?: Creator; caller: Caller }>({ channels: v.array(v.string()), from: v.string(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const keys = [...new Set(args.channels)];
      if (keys.length < 2 || keys.length > 50) throw fail("a group is 2 to 50 channels.");
      if (!keys.includes(args.from)) throw fail("its style starts from one of its channels.");
      // Convex reads these at once (Promise.all), and refuses with the first of the keys that isn't a channel.
      const rows: Doc[] = [];
      for (const key of keys) rows.push(await channelOf(tx, key));
      needFull(await withHeldGrants(tx, args.caller), rows);
      const grouped = rows.find((row) => row.group !== undefined);
      if (grouped !== undefined) throw fail(`${grouped.title as string} is in a group already: take it out of that one first.`);
      const by = byOf(args.actor);
      const at = tx.ctx.now();
      const from = rows.find((row) => row.key === args.from)!;
      const key = await freshKey(tx);
      const id = await tx.insert("channelGroups", { key, lanes: { ...lanesOf(from) }, at, by });
      for (const lane of LANES) for (const item of await itemsOf(tx, laneKey(from.key as string, lane))) await moveItem(tx, item, laneKey(key, lane));
      for (const row of rows) await tx.patch("channels", row._id, { group: key, ...(row._id === from._id ? { lanes: {} } : {}), at, by });
      return shown((await tx.get("channelGroups", id))!, rows.map((row) => row.key as string));
    });
  },
};

const setGroup: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; lanes?: Lanes; actor?: Creator; caller: Caller }>({ key: v.string(), lanes: v.optional(lanesArg), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const group = await groupOf(tx, args.key);
      const members = await membersOf(tx, group.key as string);
      needFull(await withHeldGrants(tx, args.caller), members);
      const given = args.lanes ?? {};
      for (const lane of LANES) if ((given[lane] ?? "").length > 4000) throw fail(`keep the ${lane} lane's description to 4,000 characters.`);
      const lanes: Lanes = { ...lanesOf(group) };
      for (const lane of LANES) if (given[lane] !== undefined) lanes[lane] = given[lane]!.trim();
      await tx.patch("channelGroups", group._id, { lanes, at: tx.ctx.now(), by: byOf(args.actor) });
      return shown((await tx.get("channelGroups", group._id))!, members.map((row) => row.key as string));
    });
  },
};

const addChannel: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; channel: string; actor?: Creator; caller: Caller }>({ key: v.string(), channel: v.string(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const group = await groupOf(tx, args.key);
      const channel = await channelOf(tx, args.channel);
      const members = await membersOf(tx, group.key as string);
      needFull(await withHeldGrants(tx, args.caller), [...members, channel]);
      if (channel.group === group.key) return shown(group, members.map((row) => row.key as string));
      if (channel.group !== undefined) throw fail(`${channel.title as string} is in another group: take it out of that one first.`);
      await tx.patch("channels", channel._id, { group: group.key, at: tx.ctx.now(), by: byOf(args.actor) });
      return shown(group, [...members, channel].map((row) => row.key as string));
    });
  },
};

const removeChannel: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; channel: string; actor?: Creator; caller: Caller }>({ key: v.string(), channel: v.string(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const group = await groupOf(tx, args.key);
      const members = await membersOf(tx, group.key as string);
      needFull(await withHeldGrants(tx, args.caller), members);
      const channel = members.find((row) => row.key === args.channel);
      if (channel === undefined) throw fail(`${args.channel} isn't in this group.`);
      const by = byOf(args.actor);
      await takeOut(tx, group, channel, by);
      const left = members.filter((row) => row._id !== channel._id);
      if (left.length >= 2) return { key: group.key, channels: left.map((row) => row.key), archived: false };
      for (const row of left) await takeOut(tx, group, row, by);
      await tx.patch("channelGroups", group._id, { archived: true, at: tx.ctx.now(), by });
      return { key: group.key, channels: [], archived: true };
    });
  },
};

const archiveGroup: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ key: string; actor?: Creator; caller: Caller }>({ key: v.string(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const group = await groupOf(tx, args.key);
      const members = await membersOf(tx, group.key as string);
      needFull(await withHeldGrants(tx, args.caller), members);
      const by = byOf(args.actor);
      for (const channel of members) await takeOut(tx, group, channel, by);
      await tx.patch("channelGroups", group._id, { archived: true, at: tx.ctx.now(), by });
      return { key: group.key, archived: true };
    });
  },
};

const moveIntoGroup: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const args = parse<{ item: string; actor?: Creator; caller: Caller }>({ item: v.string(), actor: v.optional(creatorFields), caller: callerArg }, raw);
    return transact(ctx, async (tx) => {
      needTeacher(args.caller);
      const place = /^[a-z]+:@([a-z0-9-]+)--([a-z]+)\//.exec(args.item);
      const lane = place?.[2] as Lane | undefined;
      if (place === null || lane === undefined || !LANES.includes(lane)) throw fail("item is a channel lane's own (<kind>:@<channel>--<lane>/<name>).");
      const channel = await channelOf(tx, place[1]!);
      if (channel.group === undefined) throw fail(`${channel.title as string} isn't in a group.`);
      const group = await groupOf(tx, channel.group as string);
      needFull(await withHeldGrants(tx, args.caller), await membersOf(tx, group.key as string));
      const item = await libraryRow(tx, args.item);
      if (item === null) throw fail(`no ${args.item}.`);
      const to = laneKey(group.key as string, lane);
      const by = byOf(args.actor);
      if ((await libraryRow(tx, keyAt(item, to))) === null) await moveItem(tx, item, to);
      else {
        await copyItem(tx, item, to, `moved in from ${channel.title as string}`, by, true);
        await tx.patch("editLibrary", item._id, { archived: true, at: tx.ctx.now(), by });
      }
      return { key: keyAt(item, to) };
    });
  },
};

type Pair = { from: string; to: string };

const followLibrary: Port = {
  kind: "mutation",
  run: (ctx, raw) => {
    const pairs = v.optional(v.array(v.object({ from: v.string(), to: v.string() })));
    const args = parse<{ moves?: Pair[]; copies?: Pair[]; fold?: { item: string; into: string }; actor?: Creator }>({ moves: pairs, copies: pairs, fold: v.optional(v.object({ item: v.string(), into: v.string() })), actor: v.optional(creatorFields) }, raw);
    return transact(ctx, async (tx) => {
      const owner = /^(?:ch|gr)-[0-9a-f]{10}$/;
      const by = byOf(args.actor);
      const counts = { moved: 0, copied: 0, folded: 0 };
      const into = async (item: Doc, place: string) => {
        if ((await libraryRow(tx, keyAt(item, place))) === null) await moveItem(tx, item, place);
        else {
          await copyItem(tx, item, place, "moved in on the channel list's deployment", by, true);
          await tx.patch("editLibrary", item._id, { archived: true, at: tx.ctx.now(), by });
        }
      };
      for (const { from, to } of [...(args.moves ?? []), ...(args.copies ?? [])]) if (!owner.test(from) || !owner.test(to)) throw fail(`${from} → ${to} isn't a pair of channel or group keys.`);
      for (const { from, to } of args.moves ?? [])
        for (const lane of LANES)
          for (const item of await itemsOf(tx, laneKey(from, lane))) {
            await into(item, laneKey(to, lane));
            counts.moved++;
          }
      for (const { from, to } of args.copies ?? [])
        for (const lane of LANES)
          for (const item of await itemsOf(tx, laneKey(from, lane))) if (item.archived !== true && (await copyItem(tx, item, laneKey(to, lane), "kept from its group on the channel list's deployment", by))) counts.copied++;
      if (args.fold !== undefined) {
        const place = /^((?:ch|gr)-[0-9a-f]{10})--([a-z]+)$/.exec(args.fold.into);
        if (place === null || !LANES.includes(place[2] as Lane)) throw fail("fold.into is a lane's place (<group>--<lane>).");
        const item = await libraryRow(tx, args.fold.item);
        if (item !== null && item.archived !== true && !(item.key as string).startsWith(`${item.kind as string}:@${args.fold.into}/`)) {
          await into(item, args.fold.into);
          counts.folded++;
        }
      }
      return counts;
    });
  },
};

export const groupPorts: [string, Port][] = [
  ["groups:listGroups", listGroups],
  ["groups:makeGroup", makeGroup],
  ["groups:setGroup", setGroup],
  ["groups:addChannel", addChannel],
  ["groups:removeChannel", removeChannel],
  ["groups:archiveGroup", archiveGroup],
  ["groups:moveIntoGroup", moveIntoGroup],
  ["groups:followLibrary", followLibrary],
];
