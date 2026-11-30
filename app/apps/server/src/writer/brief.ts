// How the evidence names a recording beside its words, by its label's role:
//
// - `hearing`: the case's main footage, in order ("Part 1", "Day 2", "the
//   trial", "sentencing", or a link with no label);
// - `supporting`: other footage of the case (surveillance, bodycam, an
//   interrogation, a 911 call), shown where the story reaches it;
// - `background`: a video about the case ("More on…", news, an explainer),
//   read for its facts and shown only where nothing else has the moment;
// - `article`: a web page, read for the case's facts.

import type { Label } from "@edit/types/writer";

/** How the evidence names a recording beside its words. */
export function describe(label: Label, hearingParts: number): string {
  const named = label.label === "" ? "" : `"${label.label}": `;
  const role =
    label.role === "hearing"
      ? hearingParts > 1
        ? `the hearing, part ${label.part ?? "?"} of ${hearingParts}`
        : "the hearing"
      : label.role === "supporting"
        ? "supporting footage, not the hearing: show it where the story reaches it (or where the court plays it), or in the intro clips"
        : label.role === "background"
          ? "background on the case, not the hearing: read it for facts; show it only for a moment nothing else has"
          : "an article";
  return `${named}${role}`;
}
