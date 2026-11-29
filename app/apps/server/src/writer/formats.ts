// Script formats: an interrogation (the default), FOIA, Courtroom, and
// compilations of several cases ("When…" or hidden).

import * as addons from "../addons.ts";
import type { Kind, Script } from "@edit/types/writer";

export type { Kind };

/** A compilation's style, from its title: "When…" or hidden. */
export type Style = "when" | "hidden";

export function style(title: string): Style {
  const lower = title.trimStart().replace(/^["“'‘]+/u, "").toLowerCase();
  if (!lower.startsWith("when")) return "hidden";
  const next = lower.slice(4);
  return next === "" || !/^[\p{L}\p{N}]/u.test(next) ? "when" : "hidden";
}

export interface Format {
  kind: Kind;
  compilation: boolean;
  style: Style;
  /**
   * A channel's script: written only from what the channel was taught
   * (lanes.ts), none of the legacy house checks. Its kind is the plain one,
   * except a courtroom case made under its channel's `court-script` add-on
   * while that channel still has it (`court`), which brings only the code a
   * courtroom script runs (its relaxed second half).
   */
  taught: boolean;
}

export function formatOf(kind: Kind, compilation: boolean, title: string, taught = false, court = false): Format {
  return { kind: taught && !(court && kind === "courtroom") ? "interrogation" : kind, compilation, style: style(title), taught };
}

/**
 * Whether a script is a courtroom case now: stored as one, and, for a
 * channel's, on a channel that still has `court-script` (as `formatOf`'s
 * `court`). A channel that turns it off has its courtroom scripts built
 * plain; their pages and voices read the same.
 */
export function courtroomNow(script: Pick<Script, "kind" | "channel">): boolean {
  if (script.kind !== "courtroom") return false;
  return typeof script.channel !== "string" || script.channel === "" || addons.courtScripts(script.channel);
}

export const isFoia = (format: Format): boolean => format.kind === "foia" && !format.compilation;
export const isCourtroom = (format: Format): boolean => format.kind === "courtroom" && !format.compilation;
export const isCourtCompilation = (format: Format): boolean => format.kind === "courtroom" && format.compilation;
export const isFoiaCompilation = (format: Format): boolean => format.kind === "foia" && format.compilation;
