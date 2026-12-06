import { ADMIN, actorOf, channelRow, EDIT, FILES, itemRow, personRow, seeded, START, versionRow } from "./_cast";
import { scenario, type Step } from "./runner";

/**
 * Channel groups (convex/groups.ts; db/ports/groups.ts), every function:
 *
 * - groups-life: listGroups, makeGroup (the starting channel's lane teaching moved in with its versions), setGroup,
 *   addChannel (one in it already, one in another group), moveIntoGroup (moved, or folded into the group's of its
 *   name as its next version), removeChannel (a copy of the group's teaching kept, the last one left taken out with
 *   it and the group put away), archiveGroup; refusals for who isn't a teacher or doesn't see every channel in full;
 *   lost responses retried.
 * - groups-follow: followLibrary, the relay's own: moves, copies and a fold followed in this library, what it doesn't
 *   have skipped, a pair that isn't keys refused with nothing moved.
 */

const A = "ch-aaaaaaaa01";
const B = "ch-bbbbbbbb02";
const C = "ch-cccccccc03";
const D = "ch-dddddddd04";
const OLD = "gr-eeeeeeee05";

const TEACHER = { sub: seeded("accountPeople", 1), admin: false, perms: ["use", "agent.teach", `channel.${A}`, `channel.${B}`, `channel.${C}`] };
/** Sees C by its label alone: may not change a group with it. */
const LABEL_TEACHER = { sub: seeded("accountPeople", 2), admin: false, perms: ["use", "agent.teach", `channel.${A}`, `channel.${B}`, `channel.${C}.label`] };
const EDITOR = { sub: "person-e", admin: false, perms: ["use", "edit.bodycam", `channel.${A}`] };

const people = [personRow("teacher@example.com", ["edit:use", "edit:agent.teach"]), personRow("label@example.com", ["edit:use", "edit:agent.teach"])];

const channels = [
  channelRow(A, "Alpha", { lanes: { ideas: "Alpha ideas", edit: "Alpha edits" } }),
  channelRow(B, "Beta", { lanes: { edit: "Beta edits" } }),
  channelRow(C, "Charlie"),
  channelRow(D, "Delta", { group: OLD }),
  channelRow("ch-ffffffff06", "Foxtrot", { group: OLD, archived: true }),
];

const library = {
  editLibrary: [
    itemRow(`skill:@${A}--edit/pacing`, { current: 2, latest: 2, note: "pace", niches: [`${A}--edit`] }),
    itemRow(`template:@${A}--edit/card`, { niches: [`${A}--edit`], category: "cards" }),
    itemRow(`skill:@${A}--ideas/angles`, { niches: [`${A}--ideas`] }),
    itemRow(`skill:@${B}--edit/pacing`, { niches: [`${B}--edit`], brief: "Beta's own" }),
    itemRow(`skill:@${B}--edit/hooks`, { niches: [`${B}--edit`] }),
    itemRow(`skill:@${B}--edit/old`, { niches: [`${B}--edit`], archived: true }),
    itemRow(`skill:@${C}--script/voice`, { niches: [`${C}--script`] }),
    itemRow("skill:intro"),
  ],
  editLibraryVersions: [
    versionRow(`skill:@${A}--edit/pacing`, 1, { text: "Cut fast." }),
    versionRow(`skill:@${A}--edit/pacing`, 2, { text: "Cut faster.", source: "src-2" }),
    versionRow(`template:@${A}--edit/card`, 1, { files: FILES }),
    versionRow(`skill:@${A}--ideas/angles`, 1, { text: "Angles." }),
    versionRow(`skill:@${B}--edit/pacing`, 1, { text: "Beta pacing." }),
    versionRow(`skill:@${B}--edit/hooks`, 1, { text: "Beta hooks." }),
    versionRow(`skill:@${B}--edit/old`, 1, { text: "Old." }),
    versionRow(`skill:@${C}--script/voice`, 1, { text: "Charlie's voice." }),
    versionRow("skill:intro", 1, { text: "Intro." }),
  ],
};

const tables = ["channels", "channelGroups", "editLibrary", "editLibraryVersions"];
const TEACHER_ACTOR = actorOf(TEACHER, "Teacher");
const call = (as: Step["as"], name: string, args: Record<string, unknown>, note?: string): Step => ({ as, call: `groups:${name}`, args: as === null ? args : { actor: TEACHER_ACTOR, ...args }, ...(note ? { note } : {}) });
/** The group makeGroup makes: its key is drawn from the same values on both sides, read back from the list here. */
const list = (as: Step["as"], archived?: boolean, note?: string): Step => ({ as, call: "groups:listGroups", args: archived === undefined ? {} : { archived }, ...(note ? { note } : {}) });

const life = scenario({
  name: "groups-life",
  tables,
  start: START,
  seed: { accountPeople: people, channels, channelGroups: [{ key: OLD, lanes: { script: "Old shared" }, at: START - 1000, by: EDIT }], ...library },
  steps: [
    list(ADMIN, undefined, "the old group, its put-away channel left out"),
    list(ADMIN, true, "with it"),
    list(TEACHER, undefined, "sees none of its channels: not listed"),
    call(EDITOR, "makeGroup", { channels: [A, B], from: A }, "not a teacher"),
    call(TEACHER, "makeGroup", { channels: [A, A], from: A }, "one channel twice is one"),
    call(TEACHER, "makeGroup", { channels: [A, B], from: C }, "its style from one of its own"),
    call(TEACHER, "makeGroup", { channels: [A, "ch-9999999999", "ch-8888888888"], from: A }, "the first that isn't a channel"),
    call(TEACHER, "makeGroup", { channels: [A, D], from: A }, "Delta isn't theirs"),
    call(LABEL_TEACHER, "makeGroup", { channels: [A, C], from: A }, "Charlie by its label only"),
    call(ADMIN, "makeGroup", { channels: [A, D], from: A }, "Delta is in a group already"),
    call(ADMIN, "makeGroup", { channels: [A, "ch-ffffffff06"], from: A }, "a put-away channel isn't one to group"),
    call(ADMIN, "makeGroup", { channels: Array.from({ length: 51 }, (_, i) => `ch-${String(i).padStart(10, "0")}`), from: "ch-0000000000" }, "more than 50"),
    call(TEACHER, "makeGroup", { channels: [A, B, C], from: A }, "made: Alpha's lanes and teaching move in"),
    list(TEACHER),
    call(TEACHER, "makeGroup", { channels: [A, B], from: A }, "its answer lost and sent again: in a group already"),
    call(EDITOR, "setGroup", { key: OLD, lanes: { edit: "x" } }, "not a teacher"),
    call(TEACHER, "setGroup", { key: OLD, lanes: { edit: "x" } }, "Delta isn't theirs"),
    call(ADMIN, "setGroup", { key: "gr-0000000000", lanes: {} }, "no such group"),
    call(ADMIN, "setGroup", { key: OLD, lanes: { ideas: "  New ideas  ", edit: "e".repeat(4001) } }, "a lane too long"),
    call(ADMIN, "setGroup", { key: OLD, lanes: { ideas: "  New ideas  " } }, "the old group's ideas lane"),
    call(ADMIN, "setGroup", { key: OLD }, "nothing given: as it was"),
    call(ADMIN, "addChannel", { key: OLD, channel: A }, "Alpha is in another group"),
    call(ADMIN, "addChannel", { key: OLD, channel: D }, "in it already"),
    call(ADMIN, "addChannel", { key: OLD, channel: "ch-9999999999" }, "no such channel"),
    call(TEACHER, "moveIntoGroup", { item: "skill:intro" }, "not a lane's"),
    call(TEACHER, "moveIntoGroup", { item: `skill:@${B}--music/x` }, "not a lane"),
    call(TEACHER, "moveIntoGroup", { item: `skill:@${D}--edit/x` }, "Delta's group isn't theirs"),
    call(TEACHER, "moveIntoGroup", { item: `skill:@${B}--edit/missing` }, "no such item"),
    call(TEACHER, "moveIntoGroup", { item: `skill:@${B}--edit/hooks` }, "moved into the group"),
    call(TEACHER, "moveIntoGroup", { item: `skill:@${B}--edit/pacing` }, "folded into the group's pacing: its next version, Beta's put away"),
    call(TEACHER, "moveIntoGroup", { item: `skill:@${B}--edit/pacing` }, "its answer lost and sent again: folded again"),
    call(LABEL_TEACHER, "removeChannel", { key: OLD, channel: D }, "not every channel theirs"),
    call(TEACHER, "removeChannel", { key: OLD, channel: A }, "not theirs"),
    call(ADMIN, "removeChannel", { key: OLD, channel: A }, "Alpha isn't in it"),
    call(ADMIN, "removeChannel", { key: OLD, channel: D }, "Delta out: the one left (put away) too, the group put away"),
    call(ADMIN, "removeChannel", { key: OLD, channel: D }, "its answer lost and sent again: no such group"),
    list(ADMIN, true),
    { as: ADMIN, call: "edit:listLibrary", kind: "query", args: { kind: "skill", owned: true }, note: "the teaching, after" },
    { as: ADMIN, call: "edit:listLibrary", kind: "query", args: { kind: "template", owned: true } },
    { as: ADMIN, call: "channels:listChannels", args: { archived: true } },
  ],
});

/** Takes a channel out, archives a group: with the group made in `life`'s way, its key read from the list. */
const out = scenario({
  name: "groups-out",
  tables,
  start: START,
  seed: {
    accountPeople: people,
    channels: [channelRow(A, "Alpha", { group: OLD, lanes: { edit: "Alpha's own" } }), channelRow(B, "Beta", { group: OLD }), channelRow(C, "Charlie", { group: OLD })],
    channelGroups: [{ key: OLD, lanes: { edit: "Shared edits", script: "s".repeat(3990) }, at: START - 1000, by: EDIT }],
    editLibrary: [
      itemRow(`skill:@${OLD}--edit/pacing`, { current: 1, latest: 2, niches: [`${OLD}--edit`], note: "pace", brief: "b", category: "c" }),
      itemRow(`template:@${OLD}--edit/card`, { niches: [`${OLD}--edit`] }),
      itemRow(`skill:@${OLD}--edit/gone`, { niches: [`${OLD}--edit`], archived: true }),
      itemRow(`skill:@${OLD}--ideas/novers`, { current: 3, latest: 3 }),
      itemRow(`skill:@${A}--edit/pacing`, { niches: [`${A}--edit`] }),
      itemRow(`template:@${B}--edit/card`, { niches: [`${B}--edit`], archived: true }),
    ],
    editLibraryVersions: [
      versionRow(`skill:@${OLD}--edit/pacing`, 1, { text: "Shared pacing.", source: "s1" }),
      versionRow(`skill:@${OLD}--edit/pacing`, 2, { text: "A proposal." }),
      versionRow(`template:@${OLD}--edit/card`, 1, { files: FILES }),
      versionRow(`skill:@${OLD}--edit/gone`, 1, { text: "Gone." }),
      versionRow(`skill:@${A}--edit/pacing`, 1, { text: "Alpha's own pacing." }),
      versionRow(`template:@${B}--edit/card`, 1, { files: FILES }),
    ],
  },
  steps: [
    call(EDITOR, "removeChannel", { key: OLD, channel: A }, "not a teacher"),
    call(TEACHER, "removeChannel", { key: OLD, channel: A }, "Alpha out: a copy of the group's teaching, its own kept; its lanes joined"),
    call(TEACHER, "removeChannel", { key: OLD, channel: A }, "its answer lost and sent again: not in it"),
    list(TEACHER),
    call(ADMIN, "addChannel", { key: OLD, channel: A }, "back in: its teaching its exceptions now"),
    call(EDITOR, "archiveGroup", { key: OLD }, "not a teacher"),
    call(LABEL_TEACHER, "archiveGroup", { key: OLD }, "Charlie by its label only"),
    call(TEACHER, "archiveGroup", { key: "gr-0000000000" }, "no such group"),
    call(TEACHER, "archiveGroup", { key: OLD }, "put away: every channel out with a copy"),
    call(TEACHER, "archiveGroup", { key: OLD }, "its answer lost and sent again: no such group"),
    list(ADMIN, true, "none"),
    call(ADMIN, "addChannel", { key: OLD, channel: A }, "a put-away group takes none"),
  ],
});

const follow = (args: Record<string, unknown>, note: string): Step => ({ as: null, call: "groups:followLibrary", args, note });
const G = "gr-1234567890";

const follows = scenario({
  name: "groups-follow",
  tables: ["editLibrary", "editLibraryVersions"],
  start: START,
  seed: { accountPeople: people, ...library },
  steps: [
    follow({ moves: [{ from: A, to: "inspector" }] }, "not a key: nothing moved"),
    follow({ moves: [{ from: A, to: G }], actor: TEACHER_ACTOR }, "makeGroup followed: Alpha's lanes moved into the group's"),
    follow({ moves: [{ from: A, to: G }] }, "again: nothing left to move"),
    follow({ moves: [{ from: B, to: G }] }, "a name there already: the next version, Beta's put away"),
    follow({ copies: [{ from: G, to: C }, { from: G, to: D }] }, "removeChannel followed: copies where there's none of that name"),
    follow({ copies: [{ from: G, to: C }] }, "again: none copied"),
    follow({ fold: { item: `skill:@${C}--script/voice`, into: `${G}--script` } }, "moveIntoGroup followed"),
    follow({ fold: { item: `skill:@${C}--script/voice`, into: `${G}--script` } }, "again: put away, skipped"),
    follow({ fold: { item: "skill:missing", into: `${G}--script` } }, "what this library doesn't have"),
    follow({ fold: { item: "skill:intro", into: `${G}--music` } }, "not a lane's place"),
    follow({ fold: { item: "skill:intro" } }, "no into"),
    follow({}, "nothing to follow"),
  ],
});

export default [life, out, follows];
