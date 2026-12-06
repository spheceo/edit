import { ADMIN, actorOf, channelRow, DAY, EDIT, FILES, itemRow, NOBODY, personRow, projectRow, seeded, START, ucOf, versionRow, youtubeOf } from "./_cast";
import { scenario, type Step } from "./runner";

/**
 * Channels (convex/channels.ts and channelFields.ts; db/ports/channels.ts), every function:
 *
 * - channels-reads: listChannels, getChannel: in full, by its label (masked, "Channel N" or its own label), not at
 *   all, a grant held since the token was issued, put away ones, the relay's own calls.
 * - channels-adds: saveChannel and addPlaceholder: a teacher who isn't an admin given the channel they add in the same
 *   transaction (their accountPeople row and an accountAudit entry), an admin and the relay given nothing, one added
 *   again (a lost response retried: the same row, no second grant), one that's here already refused without its name
 *   to who doesn't see it in full, brought back when put away; linkChannel: a placeholder linked, refusals.
 * - channels-settings: setChannel (each field set, unset and left out; label-only and unseen callers; every range and
 *   shape refused) and archiveChannel (put away, brought back, by whom).
 * - channels-internal: rekey and remapKeys (dry run, for real, dropping the list, a key taken), the library's lanes,
 *   projects, ideas, thumbnails, scripts and grants with them.
 */

const ALPHA = "ch-1111111111";
const BETA = "ch-2222222222";
const GAMMA = "ch-3333333333";
const DELTA = "ch-4444444444";

const TEACHER = { sub: seeded("accountPeople", 1), admin: false, perms: ["use", "agent.teach", `channel.${ALPHA}`, `channel.${BETA}.label`] };
/** Holds GAMMA since their token, by its label; and ALPHA in full and by its label: label only wins. */
const EDITOR = { sub: seeded("accountPeople", 2), admin: false, perms: ["use", "edit.bodycam", `channel.${ALPHA}`, `channel.${ALPHA}.label`] };
/** A teacher who sees none of them. */
const OTHER_TEACHER = { sub: seeded("accountPeople", 3), admin: false, perms: ["use", "agent.teach"] };
/** An admin by accounts (and so in their token). */
const ADMIN_PERSON = { sub: seeded("accountPeople", 4), admin: true, perms: ["use"] };
/** A teacher holding BETA in full since their token. */
const LATE_TEACHER = { sub: seeded("accountPeople", 5), admin: false, perms: ["use", "agent.teach"] };
/** A teacher whose accounts row is gone (removed since their token). */
const GONE_TEACHER = { sub: "person-gone", admin: false, perms: ["use", "agent.teach"] };
/** The admin's row, by a token from before they were made one. */
const MADE_ADMIN = { sub: seeded("accountPeople", 4), admin: false, perms: ["use", "agent.teach", `channel.${ALPHA}`] };

const people = [
  personRow("teacher@example.com", ["edit:use", "edit:agent.teach", `edit:channel.${ALPHA}`, `edit:channel.${BETA}.label`]),
  personRow("editor@example.com", ["edit:use", "edit:edit.bodycam", `edit:channel.${GAMMA}.label`]),
  personRow("other@example.com", ["edit:use", "edit:agent.teach"]),
  personRow("admin@example.com", ["accounts:admin"]),
  personRow("late@example.com", ["edit:use", "edit:agent.teach", `edit:channel.${BETA}`]),
];

const channels = [
  channelRow(ALPHA, "Alpha Cases", { youtubeId: ucOf("a"), handle: "alphacases", avatar: "https://yt/a.png", subscribers: 1200, videos: 40, views: 90000, country: "US", publishedAt: "2020-01-01T00:00:00Z", narration: { kind: "voice", id: "v1", name: "Adam" }, lanes: { ideas: "Cold cases", edit: "Fast cuts" }, watermark: "drive-file-1234567", trello: { boardId: "a".repeat(24), name: "Alpha board", url: "https://trello.com/b/alpha", lanes: [{ id: "b".repeat(24), name: "Ideas" }] }, competitors: "Beta Cases", at: START - 3 * DAY }),
  channelRow(BETA, "Beta Cases", { youtubeId: ucOf("b"), label: "Bodycam Channel 1", compilation: true, style: "interrogation", at: START - 2 * DAY }),
  channelRow(GAMMA, "Gamma", { archived: true, at: START - DAY }),
  channelRow(DELTA, "Delta Placeholder", { fetchedAt: 0 }),
];

const seed = { accountPeople: people, channels };
const tables = ["channels", "accountPeople", "accountAudit"];

const reads = scenario({
  name: "channels-reads",
  tables,
  start: START,
  seed,
  steps: [
    { as: ADMIN, call: "channels:listChannels", args: {}, note: "every channel, the newest change first, put away ones left out" },
    { as: ADMIN, call: "channels:listChannels", args: { archived: true } },
    { as: TEACHER, call: "channels:listChannels", args: { archived: true }, note: "one in full, one masked by its label" },
    { as: EDITOR, call: "channels:listChannels", args: {}, note: "label only wins; one held since, put away" },
    { as: EDITOR, call: "channels:listChannels", args: { archived: true }, note: "the one held since, masked as 'Channel N'" },
    { as: LATE_TEACHER, call: "channels:listChannels", args: {}, note: "held since their token, in full" },
    { as: OTHER_TEACHER, call: "channels:listChannels", args: {}, note: "none" },
    { as: null, call: "channels:listChannels", args: {}, note: "the relay's own: in full" },
    { as: NOBODY, call: "channels:listChannels", args: {}, note: "no person: none" },
    { as: TEACHER, call: "channels:listChannels", args: { archived: "yes" }, note: "not a boolean" },
    { as: TEACHER, call: "channels:getChannel", args: { key: ALPHA } },
    { as: TEACHER, call: "channels:getChannel", args: { key: BETA }, note: "masked" },
    { as: TEACHER, call: "channels:getChannel", args: { key: GAMMA }, note: "not theirs: null" },
    { as: EDITOR, call: "channels:getChannel", args: { key: GAMMA }, note: "held since: masked, put away" },
    { as: TEACHER, call: "channels:getChannel", args: { key: "ch-9999999999" }, note: "none" },
    { as: ADMIN_PERSON, call: "channels:getChannel", args: { key: DELTA } },
    { as: TEACHER, call: "channels:getChannel", args: {}, note: "no key" },
  ],
});

const TEACHER_ACTOR = actorOf(TEACHER, "Teacher");
const save = (as: Step["as"], youtube: Record<string, unknown>, note: string, actor: Record<string, unknown> | undefined = TEACHER_ACTOR): Step => ({ as, call: "channels:saveChannel", args: { youtube, ...(actor ? { actor } : {}) }, note });

const adds = scenario({
  name: "channels-adds",
  tables,
  start: START,
  seed,
  steps: [
    save(EDITOR, youtubeOf(ucOf("e"), "Echo"), "not a teacher"),
    save(TEACHER, youtubeOf("UC-short", "Echo"), "not a YouTube channel's id"),
    save(TEACHER, youtubeOf(ucOf("e"), "   "), "no title"),
    save(TEACHER, { youtubeId: ucOf("e"), title: "Echo" }, "no description"),
    save(TEACHER, { ...youtubeOf(ucOf("e"), "Echo"), views: "many" }, "views not a number"),
    save(TEACHER, youtubeOf(ucOf("e"), `Echo ${"x".repeat(300)}`, { handle: "@echo", description: "d".repeat(6000), subscribers: 10, avatar: "https://yt/e.png" }), "added: given to its teacher, in full, with the grant logged"),
    save(TEACHER, youtubeOf(ucOf("e"), "Echo Cases", { handle: "@echocases" }), "its answer lost and sent again: the same row read again, no second grant"),
    { as: TEACHER, call: "channels:listChannels", args: {}, note: "their token doesn't carry it yet: the grant held does" },
    save(OTHER_TEACHER, youtubeOf(ucOf("e"), "Echo"), "here already, not theirs: refused without its name"),
    save(TEACHER, youtubeOf(ucOf("b"), "Beta"), "here already, theirs by its label: refused without its name"),
    { as: TEACHER, call: "channels:archiveChannel", args: { key: ALPHA, archived: true, actor: TEACHER_ACTOR }, note: "put away" },
    save(TEACHER, youtubeOf(ucOf("a"), "Alpha Cases, again"), "added again: back"),
    save(ADMIN_PERSON, youtubeOf(ucOf("f"), "Foxtrot"), "an admin is given nothing", actorOf(ADMIN_PERSON, "Admin")),
    save(null, youtubeOf(ucOf("g"), "Golf"), "the relay's own: nobody given it, Edit its maker", undefined),
    save(LATE_TEACHER, youtubeOf(ucOf("h"), "Hotel"), "a second teacher's: given it too", actorOf(LATE_TEACHER, "Late")),
    { as: GONE_TEACHER, call: "channels:addPlaceholder", args: { title: "November" }, note: "a teacher with no accounts row: added, nobody given it" },
    { as: MADE_ADMIN, call: "channels:addPlaceholder", args: { title: "Oscar" }, note: "made an admin since their token: given nothing, as an admin" },
    { as: MADE_ADMIN, call: "channels:listChannels", args: {}, note: "their token's grants alone: an admin's row holds none" },
    { as: TEACHER, call: "channels:addPlaceholder", args: { title: "  India  ", actor: TEACHER_ACTOR }, note: "a placeholder: given to its teacher" },
    { as: TEACHER, call: "channels:addPlaceholder", args: { title: "   ", actor: TEACHER_ACTOR }, note: "no name" },
    { as: EDITOR, call: "channels:addPlaceholder", args: { title: "Juliet" }, note: "not a teacher" },
    { as: ADMIN, call: "channels:addPlaceholder", args: { title: "K".repeat(250) }, note: "an admin's, the name cut to 200" },
    { as: TEACHER, call: "channels:linkChannel", args: { key: DELTA, youtube: youtubeOf(ucOf("d"), "Delta Cases", { handle: "@delta" }), actor: TEACHER_ACTOR }, note: "not theirs" },
    { as: LATE_TEACHER, call: "channels:linkChannel", args: { key: BETA, youtube: youtubeOf(ucOf("k"), "Kilo") }, note: "linked already" },
    { as: ADMIN, call: "channels:linkChannel", args: { key: DELTA, youtube: youtubeOf(ucOf("a"), "Alpha") }, note: "that YouTube channel is one here: named to who sees it in full" },
    { as: ADMIN, call: "channels:linkChannel", args: { key: "ch-9999999999", youtube: youtubeOf(ucOf("l"), "Lima") }, note: "no such channel" },
    { as: ADMIN, call: "channels:linkChannel", args: { key: DELTA, youtube: youtubeOf("UCnope", "Lima") }, note: "not an id" },
    { as: ADMIN, call: "channels:linkChannel", args: { key: DELTA, youtube: youtubeOf(ucOf("d"), "Delta Cases", { handle: "@delta", country: "GB" }), actor: actorOf(ADMIN, "Admin") }, note: "linked: its key and lanes kept" },
    { as: ADMIN, call: "channels:linkChannel", args: { key: DELTA, youtube: youtubeOf(ucOf("d"), "Delta Cases") }, note: "its answer lost and sent again: linked already" },
    { as: EDITOR, call: "channels:linkChannel", args: { key: DELTA, youtube: youtubeOf(ucOf("m"), "Mike") }, note: "not a teacher" },
    { as: ADMIN, call: "channels:listChannels", args: { archived: true } },
    { as: TEACHER, call: "channels:listChannels", args: { archived: true } },
  ],
});

const set = (as: Step["as"], args: Record<string, unknown>, note: string): Step => ({ as, call: "channels:setChannel", args: { actor: TEACHER_ACTOR, ...args }, note });
const SHA = "c".repeat(64);
const LOOK = { opacity: 0.5, size: 0.1, speed: 0.04, motion: true };
const BOARD = { boardId: "d".repeat(24), name: "New board", url: "https://trello.com/b/new", lanes: [{ id: "e".repeat(24), name: "Inbox" }] };

const settings = scenario({
  name: "channels-settings",
  tables,
  start: START,
  seed,
  steps: [
    set(EDITOR, { key: ALPHA, compilation: true }, "not a teacher"),
    set(TEACHER, { key: "ch-9999999999", compilation: true }, "no such channel"),
    set(OTHER_TEACHER, { key: ALPHA, compilation: true }, "not theirs: as if there were none"),
    set(TEACHER, { key: ALPHA, narration: { kind: "voice", id: "  v2  ", name: "N".repeat(250) }, style: "courtroom", compilation: true, lanes: { ideas: "  Old cases  ", script: "Short lines" }, label: "  Bodycam Channel 2  " }, "how its videos are made, its lanes and its label"),
    set(TEACHER, { key: ALPHA, narration: { kind: "recorded" }, style: null, label: "" }, "recorded; its style its narration's again; its label 'Channel N' again"),
    set(TEACHER, { key: ALPHA, watermark: { sha256: SHA, ext: "png" }, watermarkLook: LOOK }, "an uploaded watermark and its look"),
    set(TEACHER, { key: ALPHA, watermark: "drive-file-7654321" }, "a Drive one instead: the upload goes"),
    set(TEACHER, { key: ALPHA, watermark: null, watermarkLook: null }, "none, and the house look"),
    set(TEACHER, { key: ALPHA, trello: BOARD, competitors: "  Gamma, Delta  " }, "a board and competitors"),
    set(TEACHER, { key: ALPHA, trello: null, competitors: "   " }, "no board, no competitors"),
    set(TEACHER, { key: ALPHA, compilation: true }, "its answer lost and sent again"),
    set(TEACHER, { key: BETA, lanes: { thumbnails: "Red arrows" }, label: "Bodycam 1" }, "by its label: its lanes and label"),
    set(TEACHER, { key: BETA, watermark: "drive-file-7654321" }, "by its label: not its watermark"),
    set(TEACHER, { key: BETA, watermarkLook: LOOK }, "nor its look"),
    set(TEACHER, { key: BETA, trello: null }, "nor its board"),
    set(TEACHER, { key: BETA, competitors: "x" }, "nor its competitors"),
    set(TEACHER, { key: ALPHA, watermark: "short" }, "not a Drive id"),
    set(TEACHER, { key: ALPHA, watermark: { sha256: "nothex", ext: "png" } }, "not a sha256"),
    set(TEACHER, { key: ALPHA, watermark: { sha256: SHA, ext: "gif" } }, "not a picture it keeps"),
    set(TEACHER, { key: ALPHA, watermarkLook: { ...LOOK, opacity: 0.01 } }, "too faint"),
    set(TEACHER, { key: ALPHA, watermarkLook: { ...LOOK, size: 0.9 } }, "too big"),
    set(TEACHER, { key: ALPHA, watermarkLook: { ...LOOK, speed: 0.6 } }, "too fast"),
    set(TEACHER, { key: ALPHA, watermarkLook: { opacity: 0.5, size: 0.1, speed: 0.04 } }, "no motion"),
    set(TEACHER, { key: ALPHA, narration: { kind: "voice", id: "   ", name: "x" } }, "a voice with no id"),
    set(TEACHER, { key: ALPHA, narration: { kind: "robot" } }, "not a narration"),
    set(TEACHER, { key: ALPHA, style: "anime" }, "not a style"),
    set(TEACHER, { key: ALPHA, lanes: { edit: "x".repeat(4001) } }, "a lane too long"),
    set(TEACHER, { key: ALPHA, lanes: { music: "x" } }, "not a lane"),
    set(TEACHER, { key: ALPHA, label: "L".repeat(61) }, "a label too long"),
    set(TEACHER, { key: ALPHA, trello: { ...BOARD, boardId: "nope" } }, "not a board id"),
    set(TEACHER, { key: ALPHA, trello: { ...BOARD, url: "https://example.com/b/x" } }, "not a trello.com/b/ link"),
    set(TEACHER, { key: ALPHA, trello: { ...BOARD, lanes: Array.from({ length: 21 }, () => ({ id: "e".repeat(24), name: "x" })) } }, "too many lanes"),
    set(TEACHER, { key: ALPHA, trello: { ...BOARD, lanes: [{ id: "short", name: "x" }] } }, "a lane not a list's id"),
    set(TEACHER, { key: ALPHA, competitors: "c".repeat(50_001) }, "too many competitors"),
    set(null, { key: DELTA, compilation: false, lanes: { edit: "Slow" } }, "the relay's own"),
    { as: EDITOR, call: "channels:archiveChannel", args: { key: ALPHA, archived: true }, note: "not a teacher" },
    { as: OTHER_TEACHER, call: "channels:archiveChannel", args: { key: ALPHA, archived: true }, note: "not theirs" },
    { as: TEACHER, call: "channels:archiveChannel", args: { key: "ch-9999999999", archived: true }, note: "no such channel" },
    { as: TEACHER, call: "channels:archiveChannel", args: { key: BETA, archived: true, actor: TEACHER_ACTOR }, note: "by its label: put away" },
    { as: TEACHER, call: "channels:archiveChannel", args: { key: BETA, archived: false, actor: TEACHER_ACTOR }, note: "by its label: not brought back" },
    { as: LATE_TEACHER, call: "channels:archiveChannel", args: { key: BETA, archived: false, actor: actorOf(LATE_TEACHER, "Late") }, note: "held since in full: back" },
    { as: EDITOR, call: "channels:archiveChannel", args: { key: GAMMA, archived: false }, note: "anyone who sees it in full brings one back, a teacher or not: by its label, no" },
    { as: ADMIN, call: "channels:archiveChannel", args: { key: GAMMA, archived: false }, note: "an admin" },
    { as: TEACHER, call: "channels:archiveChannel", args: { key: ALPHA }, note: "archived missing" },
    { as: ADMIN, call: "channels:listChannels", args: { archived: true } },
    { as: TEACHER, call: "channels:getChannel", args: { key: BETA } },
  ],
});

const internal = (call: string, args: Record<string, unknown>, note?: string): Step => ({ as: null, internal: true, call, args, ...(note ? { note } : {}) });
const OLD = "inspectorted";
const OLD_GROUP = "gr-oldoldold1";

const keySeed = {
  accountPeople: [personRow("a@example.com", ["edit:use", `edit:channel.${OLD}`]), personRow("b@example.com", ["edit:use", `edit:channel.${OLD}.label`, "edit:channel.other"]), personRow("c@example.com", ["edit:use"])],
  channels: [channelRow(OLD, "Inspector Ted"), channelRow("other", "Other"), channelRow(ALPHA, "Alpha", { group: OLD_GROUP })],
  channelGroups: [{ key: OLD_GROUP, lanes: { edit: "shared" }, at: START - DAY, by: EDIT }],
  editLibrary: [itemRow(`skill:@${OLD}--script/hooks`, { niches: [`${OLD}--script`] }), itemRow(`template:@${OLD_GROUP}--edit/card`, { niches: [`${OLD_GROUP}--edit`, "bodycam"] }), itemRow("skill:intro")],
  editLibraryVersions: [versionRow(`skill:@${OLD}--script/hooks`, 1, { text: "Hook." }), versionRow(`template:@${OLD_GROUP}--edit/card`, 1, { files: FILES, from: { key: `skill:@${OLD}--script/hooks`, n: 1 } }), versionRow("skill:intro", 1, { text: "Intro." })],
  editProjects: [projectRow("p1", { style: "bodycam", channel: OLD }, 1), projectRow("p2", { style: "bodycam" }, 2)],
  ideas: [
    { ideaId: "i1", workspace: "bodycam", rev: 1, body: { channel: OLD, title: "One" }, summary: { channel: OLD }, updatedAt: START - DAY, updatedBy: "x" },
    { ideaId: "i2", workspace: "bodycam", rev: 1, body: { title: "Two" }, summary: { channel: "other" }, updatedAt: START - DAY, updatedBy: "x" },
  ],
  thumbnails: [{ thumbId: "t1", rev: 1, body: { channel: OLD }, summary: {}, updatedAt: START - DAY, updatedBy: "x" }],
  writerScripts: [
    { scriptId: "s1", title: "S1", rev: 1, bodyKey: "writer/scripts/s1", bodySize: 10, files: [], summary: { channel: OLD, kind: "interrogation" }, updatedAt: START - DAY, updatedBy: "x" },
    { scriptId: "s2", title: "S2", rev: 1, bodyKey: "writer/scripts/s2", bodySize: 10, files: [], summary: { kind: "foia" }, updatedAt: START - DAY, updatedBy: "x" },
  ],
};
const keyTables = ["channels", "channelGroups", "accountPeople", "editLibrary", "editLibraryVersions", "editProjects", "ideas", "thumbnails", "writerScripts"];

const keysRekey = scenario({
  name: "channels-rekey",
  tables: keyTables,
  start: START,
  stored: ["p1", "p2"],
  seed: keySeed,
  steps: [
    internal("channels:rekey", { from: "nothing" }, "no such channel"),
    internal("channels:rekey", { from: ALPHA }, "meaningless already"),
    internal("channels:rekey", { from: OLD }, "moved everywhere it's named"),
    internal("channels:rekey", { from: OLD }, "run again: it isn't there by that key"),
    internal("channels:rekey", {}, "no from"),
  ],
});

const keysRemap = scenario({
  name: "channels-remap",
  tables: keyTables,
  start: START,
  stored: ["p1", "p2"],
  seed: keySeed,
  steps: [
    internal("channels:remapKeys", { pairs: [{ from: OLD, to: OLD }] }, "not a pair"),
    internal("channels:remapKeys", { pairs: [{ from: "Bad Key", to: "x" }] }, "not a key"),
    internal("channels:remapKeys", { pairs: [{ from: OLD, to: "ch-5555555555" }, { from: OLD_GROUP, to: "gr-5555555555" }], dryRun: true }, "counted, nothing changed"),
    internal("channels:remapKeys", { pairs: [{ from: OLD, to: "ch-5555555555" }, { from: OLD_GROUP, to: "gr-5555555555" }, { from: "other", to: "ch-6666666666" }] }, "moved"),
    internal("channels:remapKeys", { pairs: [{ from: "ch-5555555555", to: "ch-7777777777" }], drop: true, dryRun: true }, "dropping, counted"),
    internal("channels:remapKeys", { pairs: [{ from: "ch-5555555555", to: "ch-7777777777" }], drop: true }, "dropping the list"),
  ],
});

const keysTaken = scenario({
  name: "channels-remap-taken",
  tables: keyTables,
  start: START,
  stored: ["p1", "p2"],
  seed: { ...keySeed, editLibrary: [...keySeed.editLibrary, itemRow("skill:@ch-5555555555--script/hooks")] },
  steps: [internal("channels:remapKeys", { pairs: [{ from: OLD, to: "ch-5555555555" }] }, "a key taken in the library: nothing moved, the grants neither")],
});

export default [reads, adds, settings, keysRekey, keysRemap, keysTaken];
