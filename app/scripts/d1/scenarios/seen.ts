import { scenario } from "./runner";

/**
 * The example scenario (edit:markSeen and edit:listSeen, ports/seen.ts): what
 * a porter writes for each area. Steps in order, each as someone, with the
 * checks in the order Convex makes them (who's asking, then the key), a late
 * mark from another computer, a clock running ahead, and two people's marks
 * kept apart. `bun scripts/d1/scenarios/run.ts seen` must list nothing.
 */

const SPHE = { sub: "person-s", admin: false, perms: ["use", "edit.bodycam"] };
const JJ = { sub: "person-j", admin: false, perms: ["use", "video.subtitles"] };
const START = 1_800_000_000_000;

export default scenario({
  name: "seen",
  tables: ["editSeen"],
  start: START,
  seed: { editSeen: [{ sub: "person-j", key: "idea:i1", at: START - 86_400_000 }] },
  steps: [
    { as: null, call: "edit:listSeen", kind: "query", note: "nobody signed in" },
    { as: { ...SPHE, sub: "" }, call: "edit:markSeen", args: { key: "edit:p1" }, note: "no one in particular" },
    { as: SPHE, call: "edit:markSeen", args: { key: "edit:p1" } },
    { as: SPHE, call: "edit:markSeen", args: { key: "p1" }, note: "not a kind of thing" },
    { as: SPHE, call: "edit:markSeen", args: { key: 7 }, note: "not a string" },
    { as: SPHE, call: "edit:markSeen", args: { key: "edit:p1", at: START - 60_000 }, note: "late, from another computer" },
    { as: SPHE, call: "edit:markSeen", args: { key: "script:s1", at: START + 10 * 86_400_000 }, note: "a clock running ahead" },
    { as: JJ, call: "edit:markSeen", args: { key: "edit:p1" }, wait: 5_000 },
    { as: SPHE, call: "edit:markSeen", args: { key: "edit:p1" }, wait: 60_000, note: "opened again" },
    { as: SPHE, call: "edit:listSeen", kind: "query" },
    { as: JJ, call: "edit:listSeen", kind: "query" },
  ],
});
