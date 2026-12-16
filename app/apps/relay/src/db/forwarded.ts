// Every Convex function the relay forwards or calls itself (cloud.ts, writer_cloud.ts, ideas.ts, machines.ts, the
// review site's calls in feedback.ts, its crons, the daily upload sweep it runs on D1 (`edit:sweepUploads`, Convex's
// own cron before), the idle scripts' archive beside the footage sweep and the channel follow-up), and every one the
// accounts Worker calls (its store, over the same D1 and backend state): what D1 must have a port of before the
// backend may be "d1" (backend.ts). Kept out of the Worker's entry (index.ts): workerd takes every export of the entry
// as a handler.

import { EDIT_CALLS } from "../authz";
import { REVIEW_CALLS, WRITER_READS } from "../cloud";
import { CALLS as FEEDBACK_CALLS } from "../feedback";
import { IDEA_FUNCTIONS } from "../ideas";
import { CALLS } from "../machines";
import { WRITER_FUNCTIONS } from "../writer_cloud";
import { ACCOUNTS_FUNCTIONS } from "./accounts-functions";

export function forwardedFunctions(): string[] {
  return [...new Set([...EDIT_CALLS.keys(), ...REVIEW_CALLS.keys(), ...WRITER_READS, ...Object.keys(WRITER_FUNCTIONS), ...IDEA_FUNCTIONS.keys(), ...Object.keys(FEEDBACK_CALLS).map((name) => `reviewPage:${name}`), "cleanup:due", "cleanup:settle", "footage:sweep", "footage:archiveScripts", "edit:sweepUploads", "groups:followLibrary", ...machineFunctions(), ...ACCOUNTS_FUNCTIONS])].sort();
}

/** The farm's and remote support's functions Edit calls through the relay (machines.ts), by their Convex names. */
function machineFunctions(): string[] {
  return Object.entries(CALLS).flatMap(([area, names]) => Object.keys(names).map((name) => `${area === "farm" ? "editFarm" : "editSupport"}:${name}`));
}
