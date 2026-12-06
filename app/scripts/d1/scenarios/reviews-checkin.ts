import { EDITOR, START, WRITER } from "./reviews-people";
import { scenario } from "./runner";

/**
 * A computer checking in (`reviews:checkIn`, ports/reviews.ts): accounts' row for it and the app, made on the
 * first, spared a write when nothing changed within 60 s, written when something did (or the 60 s passed), its
 * fields trimmed and cut to length, refusals of a bad machine id, name or app, and the retired "chosen" answer.
 */

const MAC = "mac-0123456789";
const working = { title: "Bodycam cut", stage: "Rendering" };

export default scenario({
  name: "reviews-checkin",
  tables: ["accountMachines"],
  start: START,
  steps: [
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's Mac", email: "  sphe@example.com  " } },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's Mac", email: "sphe@example.com" }, wait: 2000, note: "nothing changed: no write" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's MacBook", email: "sphe@example.com" }, wait: 1000, note: "renamed" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's MacBook", email: "sphe@example.com", working, busy: true }, wait: 1000 },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's MacBook", email: "sphe@example.com", working, busy: true }, wait: 1000, note: "working is written again: its keys are read back sorted" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's MacBook", email: "sphe@example.com", busy: false }, wait: 1000, note: "done: working cleared" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's MacBook", email: "sphe@example.com", busy: false }, wait: 3000, note: "unchanged" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's MacBook", email: "sphe@example.com" }, wait: 61_000, note: "past 60 s: lastSeenAt moves" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Sphe's MacBook", email: "   " }, wait: 1000, note: "a blank email: null" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: `  ${"N".repeat(80)}  ` }, wait: 1000, note: "no email: null; 80 characters fit" },
    { as: WRITER, call: "reviews:checkIn", args: { app: "writer", machine: MAC, name: "Sphe's MacBook", working: { title: "T".repeat(300), stage: "S".repeat(200) } }, note: "the same computer, another app: its own row, cut to length" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: "short", name: "Mac" }, note: "machine too short" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: "mac/0123456789", name: "Mac" }, note: "machine with a slash" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "   " }, note: "no name" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "N".repeat(81) }, note: "a long name: cut to 80" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "repack", machine: MAC, name: "Mac" }, note: "no such app" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Mac", working: { title: "x" } }, note: "working without a stage" },
    { as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: MAC, name: "Mac", extra: 1 }, note: "an argument it doesn't take" },
    { as: null, call: "reviews:checkIn", args: { app: "edit", machine: "mac-other-machine", name: "Unsigned" }, note: "no caller: the farm's own" },
  ],
});
