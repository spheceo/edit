// The chat's waiting row for work under way in the background (BackgroundRow.tsx;
// Sphe, Nov 17, like T3's background task: "◌ Waiting · <what> · 12 of 25
// pieces · 18m 04s  Stop"): a channel's end-of-turn check's, and whatever else
// the server runs on after a turn.

import type { BackgroundLine } from "./api";

/** The row's words: "Checking the edit · 2 of 5 files read"; just what, when there's nothing to count. */
export const runLine = (run: Omit<BackgroundLine, "key">) => (run.total > 0 ? `${run.label} · ${run.done} of ${run.total} ${run.unit ?? "pieces"}` : run.label);
