import { ADMIN, actorOf, channelRow, FILES, itemRow, NOBODY, personRow, projectRow, seeded, START, versionRow } from "./_cast";
import { scenario, type Step } from "./runner";

/**
 * Edit V2's library (convex/edit.ts, "V2's cloud (the library)"; db/ports/library.ts), every function:
 *
 * - library-reads: listLibrary, libraryVersions, libraryVersionsSince, libraryVersion: each kind, a project's effects,
 *   what's put away, a channel lane's and a group's items for who sees them (a grant in the token, one held since, by
 *   its label, a lane of no channel), refusals and bad arguments.
 * - library-writes: saveLibraryVersion (an item made, its next version, a proposal, a conflict, the same source saved
 *   again, a lost response retried, niches, an item put away saved again, refusals), setLibraryCurrent and
 *   archiveLibrary, then read back.
 * - library-internal: setGlobalSkill, setSkill, setLibraryNiches (and its rollback when one key is bad) and
 *   clearLibrary, the library reset.
 */

const A = "ch-aaaaaaaaaa";
const B = "ch-bbbbbbbbbb";
const D = "ch-dddddddddd";
const G = "gr-cccccccccc";
const UNLISTED = "ch-0123456789";

const TEACHER = { sub: seeded("accountPeople", 1), admin: false, perms: ["use", "agent.teach", `channel.${A}`] };
/** Holds B since their token was issued (accountPeople), and edits bodycam. */
const EDITOR = { sub: seeded("accountPeople", 2), admin: false, perms: ["use", "edit.bodycam"] };
const LABEL = { sub: "person-label", admin: false, perms: ["use", `channel.${D}.label`] };
const STRANGER = { sub: "person-x", admin: false, perms: ["use", `channel.${UNLISTED}`] };

const people = [personRow("teacher@example.com", ["edit:use", "edit:agent.teach", `edit:channel.${A}`]), personRow("editor@example.com", ["edit:use", "edit:edit.bodycam", `edit:channel.${B}`])];
const channels = [channelRow(A, "Alpha"), channelRow(B, "Beta"), channelRow(D, "Delta", { group: G })];

const library = {
  editLibrary: [
    itemRow("skill:intro", { current: 1, latest: 2, note: "always" }),
    itemRow("skill:outro", { niches: ["bodycam"] }),
    itemRow(`template:@${A}--edit/lower-third`, { niches: [`${A}--edit`] }),
    itemRow(`template:@${B}--edit/title-card`, { niches: [`${B}--edit`] }),
    itemRow(`skill:@${G}--script/hooks`, { niches: [`${G}--script`] }),
    itemRow(`skill:@${UNLISTED}--ideas/angles`),
    itemRow("template:old", { archived: true, note: "a note", brief: "a brief", category: "cards" }),
    itemRow("effect:p-court/glow", { projectId: "p-court" }),
    itemRow("effect:p-bodycam/zoom", { projectId: "p-bodycam", archived: true }),
    itemRow("niche:bodycam"),
    itemRow("sound:whoosh", { category: "whoosh" }),
  ],
  editLibraryVersions: [
    versionRow("skill:intro", 1, { text: "Say who it is.", reason: "first" }),
    versionRow("skill:intro", 2, { text: "Say who it is, then where.", reason: "sharper", from: { key: "skill:intro", n: 1 } }),
    versionRow("skill:outro", 1, { text: "End on the verdict." }),
    versionRow(`template:@${A}--edit/lower-third`, 1, { files: FILES }),
    versionRow(`template:@${B}--edit/title-card`, 1, { files: FILES }),
    versionRow(`skill:@${G}--script/hooks`, 1, { text: "Open cold." }),
    versionRow(`skill:@${UNLISTED}--ideas/angles`, 1, { text: "Find the angle." }),
    versionRow("template:old", 1, { files: FILES }),
    versionRow("effect:p-court/glow", 1, { files: FILES, source: "glow-1" }),
    versionRow("niche:bodycam", 1, { text: "Bodycam." }),
    versionRow("sound:whoosh", 1, { files: FILES }),
  ],
};

const seed = {
  accountPeople: people,
  channels,
  editProjects: [projectRow("p-bodycam", { style: "bodycam" }, 1), projectRow("p-court", { style: "courtroom" }, 2)],
  ...library,
};

const query = (as: Step["as"], call: string, args: Record<string, unknown>, note?: string): Step => ({ as, call: `edit:${call}`, kind: "query", args, ...(note ? { note } : {}) });

const reads = scenario({
  name: "library-reads",
  tables: ["editLibrary", "editLibraryVersions"],
  start: START,
  stored: ["p-bodycam", "p-court"],
  seed,
  steps: [
    query(TEACHER, "listLibrary", { kind: "skill" }, "the house's skills, no lane's (owned not asked)"),
    query(TEACHER, "listLibrary", { kind: "template", owned: true }, "their channel's lane too"),
    query(EDITOR, "listLibrary", { kind: "template", owned: true }, "a channel held since their token, not one they don't hold"),
    query(LABEL, "listLibrary", { kind: "skill", owned: true }, "a group's, by one of its channels' labels"),
    query(STRANGER, "listLibrary", { kind: "skill", owned: true }, "a lane of no channel here, by its grant"),
    query(EDITOR, "listLibrary", { kind: "template", owned: true, archived: true }, "what's put away too"),
    query(null, "listLibrary", { kind: "template", owned: true }, "the relay's own: every lane"),
    query(NOBODY, "listLibrary", { kind: "skill", owned: true }, "no person: no lane"),
    query(ADMIN, "listLibrary", { kind: "niche" }),
    query(ADMIN, "listLibrary", { kind: "sound" }),
    query(TEACHER, "listLibrary", { kind: "effect" }, "effects are a project's"),
    query(TEACHER, "listLibrary", {}, "no kind"),
    query(TEACHER, "listLibrary", { kind: "bogus" }, "not a kind"),
    query(EDITOR, "listLibrary", { projectId: "p-court" }, "a courtroom project: not theirs"),
    query(EDITOR, "listLibrary", { projectId: "p-bodycam" }, "theirs, the put-away effect left out"),
    query(EDITOR, "listLibrary", { projectId: "p-bodycam", archived: true }),
    query(EDITOR, "listLibrary", { projectId: "p-new" }, "not in the cloud: anyone's"),
    query(ADMIN, "listLibrary", { projectId: "p-court" }),
    query(TEACHER, "libraryVersions", { key: "skill:intro" }, "newest first, no text"),
    query(TEACHER, "libraryVersions", { key: "skill:intro", text: true }),
    query(EDITOR, "libraryVersions", { key: `template:@${A}--edit/lower-third` }, "a lane they don't see"),
    query(EDITOR, "libraryVersions", { key: `template:@${B}--edit/title-card`, text: true }, "one held since their token"),
    query(EDITOR, "libraryVersions", { key: "effect:p-court/glow" }, "a project not theirs"),
    query(null, "libraryVersions", { key: "effect:p-court/glow" }),
    query(TEACHER, "libraryVersions", { key: "Skill:Intro" }, "not a key"),
    query(TEACHER, "libraryVersions", { key: 7 }, "not a string"),
    query(TEACHER, "libraryVersionsSince", { key: "skill:intro", after: 1 }, "past the newest held"),
    query(TEACHER, "libraryVersionsSince", { key: "skill:intro", after: 2, text: true }, "nothing newer"),
    query(TEACHER, "libraryVersionsSince", { key: "skill:intro", after: 0, text: true }),
    query(TEACHER, "libraryVersionsSince", { key: "skill:intro" }, "no after"),
    query(EDITOR, "libraryVersionsSince", { key: `template:@${A}--edit/lower-third`, after: 0 }, "a lane they don't see"),
    query(TEACHER, "libraryVersion", { key: "skill:intro" }, "the one in use, not the newest"),
    query(TEACHER, "libraryVersion", { key: "skill:intro", n: 2 }),
    query(TEACHER, "libraryVersion", { key: "skill:intro", n: 9 }, "no such version"),
    query(TEACHER, "libraryVersion", { key: "skill:none" }, "no such item"),
    query(LABEL, "libraryVersion", { key: `skill:@${G}--script/hooks` }),
    query(LABEL, "libraryVersion", { key: `template:@${A}--edit/lower-third` }, "a lane they don't see"),
    query(STRANGER, "libraryVersion", { key: `skill:@${UNLISTED}--ideas/angles` }),
    query(EDITOR, "libraryVersion", { key: `skill:@${UNLISTED}--ideas/angles` }, "a lane of no channel, not held"),
    query(EDITOR, "libraryVersion", { key: "effect:p-bodycam/zoom" }),
    query(EDITOR, "libraryVersion", { key: "effect:p-court/glow", n: 1 }, "a project not theirs"),
    query(TEACHER, "libraryVersion", { key: "skill:intro", n: "1" }, "n not a number"),
    query(TEACHER, "libraryVersion", { key: "skill:intro", extra: true }, "an argument it doesn't take"),
  ],
});

const save = (as: Step["as"], args: Record<string, unknown>, note?: string, wait?: number): Step => ({ as, call: "edit:saveLibraryVersion", args, ...(note ? { note } : {}), ...(wait ? { wait } : {}) });
const TEACHER_ACTOR = actorOf(TEACHER, "Teacher");
const EDITOR_ACTOR = actorOf(EDITOR, "Editor");

const writes = scenario({
  name: "library-writes",
  tables: ["editLibrary", "editLibraryVersions"],
  start: START,
  stored: ["p-bodycam", "p-court"],
  seed,
  steps: [
    save(EDITOR, { key: "skill:hooks", name: "hooks", text: "Open cold.", actor: EDITOR_ACTOR }, "not a teacher"),
    save(TEACHER, { key: "skill:global", name: "global", text: "Everything.", actor: TEACHER_ACTOR }, "the global skill is Edit's own"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", files: FILES, actor: TEACHER_ACTOR }, "a skill is its text"),
    save(TEACHER, { key: "template:card", name: "card", text: "x", actor: TEACHER_ACTOR }, "a template is its files"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", text: "x", niches: ["Bodycam"], actor: TEACHER_ACTOR }, "not a niche key"),
    save(TEACHER, { key: "niche:courtroom", name: "courtroom", text: "x", niches: ["bodycam"], actor: TEACHER_ACTOR }, "a niche isn't kept by niche"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", text: "x", project: { id: "p".repeat(81), name: "long" }, actor: TEACHER_ACTOR }, "a project id too long"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", text: "Open cold.", reason: "first", note: "for openings", niches: ["interrogation", "bodycam", "bodycam"], actor: TEACHER_ACTOR }, "made"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", text: "Open colder.", reason: "a proposal", latest: 1, keep: true, actor: TEACHER_ACTOR }, "a proposal moves latest, not current"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", text: "Open colder.", reason: "a proposal", latest: 1, keep: true, actor: TEACHER_ACTOR }, "its answer lost and sent again: a conflict, nothing made"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", text: "Open coldest.", latest: 2, brief: "short", actor: TEACHER_ACTOR }, "in use at once; niches and note kept"),
    save(TEACHER, { key: "skill:fresh", name: "fresh", text: "New.", keep: true, latest: 0, actor: TEACHER_ACTOR }, "a proposal of an item not there yet: in use, there being no other"),
    save(TEACHER, { key: "skill:hooks", name: "Hooks", text: "Open coldest.", niches: [], actor: TEACHER_ACTOR }, "niches [] back in the house; its name changed with it"),
    save(TEACHER, { key: "skill:hooks", name: "hooks", text: "Open coldest.", latest: 2, actor: TEACHER_ACTOR }, "behind by two"),
    { as: TEACHER, call: "edit:setLibraryCurrent", args: { key: "skill:hooks", n: 3 }, note: "by Edit (no actor)" },
    save(EDITOR, { key: "effect:p-bodycam/glow", name: "glow", files: FILES, source: "glow-src-1", actor: EDITOR_ACTOR }, "a project's effect, by who works on it"),
    save(EDITOR, { key: "effect:p-bodycam/glow", name: "glow", files: FILES, source: "glow-src-1", project: { id: "p-bodycam", name: "The case" }, actor: EDITOR_ACTOR }, "the same code again, from a chat: nothing made, the project noted"),
    save(EDITOR, { key: "effect:p-bodycam/glow", name: "glow", files: FILES, source: "glow-src-1", project: { id: "p-other", name: "Another" }, actor: EDITOR_ACTOR }, "a third time: noted once"),
    save(EDITOR, { key: "effect:p-bodycam/glow", name: "glow", files: FILES, source: "glow-src-2", from: { key: "template:old", n: 1 }, actor: EDITOR_ACTOR }, "new code"),
    save(EDITOR, { key: "effect:p-court/glow", name: "glow", files: FILES, source: "x", actor: EDITOR_ACTOR }, "a project not theirs"),
    save(EDITOR, { key: "effect:p-bodycam/glow", name: "glow", files: FILES, niches: ["bodycam"], actor: EDITOR_ACTOR }, "an effect isn't kept by niche"),
    save(EDITOR, { key: "effect:p-bodycam/glow", name: "glow", files: FILES, niches: [], actor: EDITOR_ACTOR }, "no niches is fine"),
    save(TEACHER, { key: `template:@${A}--edit/lower-third`, name: "lower-third", files: FILES, niches: ["bodycam"], latest: 1, actor: TEACHER_ACTOR }, "a lane's own is its lane's alone"),
    save(TEACHER, { key: `template:@${B}--edit/title-card`, name: "title-card", files: FILES, actor: TEACHER_ACTOR }, "a lane they don't see"),
    save(TEACHER, { key: "template:old", name: "old", files: FILES, actor: TEACHER_ACTOR }, "saved again: back in the lists, note, brief and category kept"),
    save(null, { key: "sound:boom", name: "boom", files: FILES }, "the relay's own, nobody named: Edit's"),
    save(TEACHER, { key: "sound:boom", name: "boom", files: FILES, actor: TEACHER_ACTOR, colour: "red" }, "an argument it doesn't take"),
    save(TEACHER, { key: "sound:boom", name: "boom", files: [{ path: "a.wav", sha256: "b", size: "1" }], actor: TEACHER_ACTOR }, "a file's size not a number"),
    { as: TEACHER, call: "edit:setLibraryCurrent", args: { key: "skill:hooks", n: 1, actor: TEACHER_ACTOR }, note: "back to the first" },
    { as: TEACHER, call: "edit:setLibraryCurrent", args: { key: "skill:hooks", n: 7, actor: TEACHER_ACTOR }, note: "no such version" },
    { as: TEACHER, call: "edit:setLibraryCurrent", args: { key: "skill:nothing", n: 1, actor: TEACHER_ACTOR }, note: "no such item" },
    { as: EDITOR, call: "edit:setLibraryCurrent", args: { key: "skill:hooks", n: 2, actor: EDITOR_ACTOR }, note: "not a teacher" },
    { as: EDITOR, call: "edit:setLibraryCurrent", args: { key: "effect:p-bodycam/glow", n: 1, actor: EDITOR_ACTOR }, note: "their project's effect" },
    { as: TEACHER, call: "edit:setLibraryCurrent", args: { key: "skill:hooks", actor: TEACHER_ACTOR }, note: "no n" },
    { as: TEACHER, call: "edit:archiveLibrary", args: { key: "skill:hooks", archived: true, actor: TEACHER_ACTOR }, note: "put away" },
    { as: TEACHER, call: "edit:archiveLibrary", args: { key: "skill:hooks", archived: true, actor: TEACHER_ACTOR }, note: "its answer lost and sent again" },
    query(TEACHER, "listLibrary", { kind: "skill" }, "out of the list"),
    { as: TEACHER, call: "edit:archiveLibrary", args: { key: "skill:hooks", archived: false }, note: "back, by Edit (no actor)" },
    { as: TEACHER, call: "edit:archiveLibrary", args: { key: "skill:global", archived: true, actor: TEACHER_ACTOR }, note: "never the global skill" },
    { as: TEACHER, call: "edit:archiveLibrary", args: { key: "skill:nothing", archived: true, actor: TEACHER_ACTOR }, note: "no such item" },
    { as: TEACHER, call: "edit:archiveLibrary", args: { key: `template:@${B}--edit/title-card`, archived: true, actor: TEACHER_ACTOR }, note: "a lane they don't see" },
    query(TEACHER, "listLibrary", { kind: "skill" }),
    query(TEACHER, "listLibrary", { kind: "template", owned: true, archived: true }),
    query(EDITOR, "listLibrary", { projectId: "p-bodycam", archived: true }),
    query(TEACHER, "libraryVersions", { key: "skill:hooks", text: true }),
    query(EDITOR, "libraryVersions", { key: "effect:p-bodycam/glow" }),
    query(TEACHER, "libraryVersion", { key: "skill:hooks" }),
  ],
});

const internal = (call: string, args: Record<string, unknown>, note?: string): Step => ({ as: null, internal: true, call, args, ...(note ? { note } : {}) });

const internals = scenario({
  name: "library-internal",
  tables: ["editLibrary", "editLibraryVersions"],
  start: START,
  seed: library,
  steps: [
    internal("edit:setGlobalSkill", { text: "Be brief." }, "the global skill made"),
    internal("edit:setGlobalSkill", { text: "Be briefer." }, "its next version"),
    internal("edit:setGlobalSkill", {}, "no text"),
    internal("edit:setSkill", { name: "pacing", text: "Cut on action.", note: "when cutting", reason: "house" }, "a house skill made"),
    internal("edit:setSkill", { name: "pacing", text: "Cut on action, always.", reason: "again" }, "its next version: the note goes with replace"),
    internal("edit:setSkill", { name: "global", text: "x", reason: "no" }, "the global skill isn't set here"),
    internal("edit:setSkill", { name: "Bad Name", text: "x", reason: "no" }, "not a key"),
    internal("edit:setLibraryNiches", { keys: ["skill:intro", "sound:whoosh", "niche:bodycam", "effect:p-court/glow", `template:@${A}--edit/lower-third`, "skill:missing"], niches: ["interrogation", "bodycam", "bodycam"] }, "the house's moved; a lane's, an effect, a niche and a missing one skipped"),
    internal("edit:setLibraryNiches", { keys: ["skill:intro"], niches: [] }, "back in the house"),
    internal("edit:setLibraryNiches", { keys: ["skill:outro", "Not A Key"], niches: ["horror"] }, "a bad key after a good one: nothing kept"),
    internal("edit:setLibraryNiches", { keys: ["skill:outro"], niches: ["Horror"] }, "not a niche key"),
    internal("edit:clearLibrary", { kind: "template", keep: [`template:@${A}--edit/lower-third`] }, "the templates, but one"),
    internal("edit:clearLibrary", { kind: "template" }, "the last template"),
    internal("edit:clearLibrary", { kind: "skill", keep: ["skill:global"] }),
    internal("edit:clearLibrary", { kind: "bogus" }, "not a kind"),
    internal("edit:clearLibrary", {}, "everything left"),
    internal("edit:clearLibrary", {}, "an empty library"),
    internal("edit:setGlobalSkill", { text: "Start again." }, "after the reset: version 1 again"),
  ],
});

export default [reads, writes, internals];
