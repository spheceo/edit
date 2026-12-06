import { scenario } from "./runner";
import { ACTOR, ADMIN, IDEAS, JJ, START, SPHE, WORK } from "./fixtures/work";

/**
 * Home's Later (ports/later.ts): edit:listLater, edit:setLater,
 * edit:clearLater. Who may set aside what (an edit by its project's kind, a
 * script by its kind or style, an idea by its workspace or channel, a card by
 * working on ideas), the checks in Convex's order, a replace keeping the row,
 * done replacing a time, a retried set after a lost response, a clear twice,
 * and each person's list.
 */

export default scenario({
  name: "later",
  tables: ["editLater"],
  start: START,
  ...WORK,
  steps: [
    { as: null, call: "edit:listLater", kind: "query", note: "nothing set aside" },
    { as: SPHE, call: "edit:setLater", args: { key: "p-body" }, note: "not a kind of thing" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", until: "tomorrow" }, note: "a time that isn't a number" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", until: START + 86_400_000, colour: "red" }, note: "an argument it doesn't take" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-int", until: START + 86_400_000 }, note: "another kind's edit" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", until: START + 86_400_000, done: true }, note: "done with a time" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", until: START - 1 }, note: "a time gone" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", until: START + 86_400_000, actor: ACTOR } },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", until: START + 86_400_000, actor: ACTOR }, wait: 10, note: "again, its answer lost" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", done: true, actor: ACTOR }, note: "done: the time goes" },
    { as: SPHE, call: "edit:setLater", args: { key: "script:s-foia", until: START + 7 * 86_400_000 }, note: "a script its style edits" },
    { as: SPHE, call: "edit:setLater", args: { key: "script:s-court", until: START + 7 * 86_400_000 }, note: "a script it neither writes nor edits" },
    { as: SPHE, call: "edit:setLater", args: { key: "idea:i-int" }, note: "no ideas" },
    { as: IDEAS, call: "edit:setLater", args: { key: "idea:i-int", until: START + 86_400_000 } },
    { as: IDEAS, call: "edit:setLater", args: { key: "idea:i-chan", until: START + 86_400_000 }, note: "a channel's idea it isn't given" },
    { as: IDEAS, call: "edit:setLater", args: { key: "card:c1", done: true } },
    { as: IDEAS, call: "edit:setLater", args: { key: "idea:i-gone" }, note: "a deleted idea: anyone on ideas" },
    { as: JJ, call: "edit:setLater", args: { key: "edit:p-new", until: START + 86_400_000 }, note: "an edit not in the cloud: anyone's" },
    { as: JJ, call: "edit:setLater", args: { key: "edit:p-subs" }, note: "a subtitled edit" },
    { as: ADMIN, call: "edit:setLater", args: { key: "edit:p-chan", done: true } },
    { as: null, call: "edit:setLater", args: { key: "edit:p-int", until: START + 3 * 86_400_000 }, note: "no caller: as before" },
    { as: SPHE, call: "edit:listLater", kind: "query" },
    { as: JJ, call: "edit:listLater", kind: "query" },
    { as: IDEAS, call: "edit:listLater", kind: "query" },
    { as: ADMIN, call: "edit:listLater", kind: "query" },
    { as: SPHE, call: "edit:clearLater", args: { key: "idea:i-int" }, note: "not theirs to clear" },
    { as: IDEAS, call: "edit:clearLater", args: { key: "idea" }, note: "not a key" },
    { as: IDEAS, call: "edit:clearLater", args: { key: "idea:i-int" } },
    { as: IDEAS, call: "edit:clearLater", args: { key: "idea:i-int" }, note: "again, its answer lost" },
    { as: SPHE, call: "edit:setLater", args: { key: "edit:p-body", until: START + 2 * 86_400_000 }, wait: 120_000, note: "undone, set aside again: the same row" },
    { as: null, call: "edit:listLater", kind: "query" },
  ],
});
