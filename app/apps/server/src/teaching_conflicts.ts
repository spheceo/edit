// A lesson that contradicts what's taught already is said before it's kept
// (Sphe, Nov 18: "I don't remember the agents pointing out contradictions when
// I was saving, I think they should"). Cuffed & Caught's group had kept both
// `subtitles` ("white words in a black box, the label above in the speaker's
// colour") and `in-video-subtitles` ("all white, no speaker labels or colours,
// no box"), and two overnight edits did neither well. So `remember` asks here
// first: the rules the new one can't stand beside, each with the line it
// clashes with. Found, nothing is kept until the person says which holds
// (`settled`), and the agent changes the other so the two never stand together.
//
// A clash is between two lines about the same thing (#106, Dec 6: "one song at a time, never two overlapping" was
// refused against a lesson on crossfading one bed into the next, and a change about a title card's typing level
// against a date title's): each clash names the subject both lines govern, and a change is checked as the lesson
// will read whole, so its new words are read about what that lesson is about.
//
// The same structured check carries the person's quoted words as a hard scope limit (#119, Dec 6: "the case intros"
// must not become the cases generally or all in-case subtitles). A lesson wider than that quote, or one overruling
// another lesson wider than it permits, is refused before it is kept or drafted; only the person's explicit yes to
// the exact wider wording (`settled`) lets it through.

import * as diag from "./diag.ts";
import type { Skill } from "./agent_library.ts";

/** One rule taught already that the new lesson can't stand beside. */
export interface Conflict {
  skill: string;
  /** The line of it that clashes, as it's written. */
  line: string;
  /** In a few words, why both can't hold. */
  why: string;
  /** The one thing both lines govern (the same part of the edit, sound or moment). */
  subject?: string;
}

/** One way a lesson reaches past the person's words (#119). */
export interface ScopeProblem {
  /** broader-than-reason: the lesson itself; override-beyond-reason: it rewrites or overrules another lesson wider than the quote. */
  kind: "broader-than-reason" | "override-beyond-reason";
  /** The lesson the offending line is in (the new one's name, or the existing one it overrides). */
  skill: string;
  /** The offending line, as written there. */
  line: string;
  why: string;
  subject?: string;
}

/** The model's answer on a lesson to keep: what it contradicts, and where it reaches past its quote. */
export interface Review {
  conflicts: Conflict[] | null;
  scope: ScopeProblem[];
}

const CONFLICT_ITEM = {
  type: "object",
  properties: { skill: { type: "string" }, line: { type: "string" }, subject: { type: "string" }, why: { type: "string" } },
  required: ["skill", "line", "subject", "why"],
};

const SCHEMA = {
  type: "object",
  properties: {
    conflicts: { type: "array", items: CONFLICT_ITEM },
    scope_problems: {
      type: "array",
      items: {
        type: "object",
        properties: { kind: { type: "string", enum: ["broader-than-reason", "override-beyond-reason"] }, skill: { type: "string" }, line: { type: "string" }, subject: { type: "string" }, why: { type: "string" } },
        required: ["kind", "skill", "line", "subject", "why"],
      },
    },
  },
  required: ["conflicts", "scope_problems"],
};

const SYSTEM =
  "A teacher is keeping a new lesson for a video team's AI editor, beside the lessons it has already. " +
  "List each existing lesson line the new one contradicts: where doing both is impossible or they tell the editor opposite things about the same thing " +
  '(e.g. "white words in a black box, with speaker labels" against "all white, no box, no labels"; "music under the footage" against "no music under the footage"). ' +
  "Not a contradiction: a lesson that adds to another, narrows it with a clear scope (\"only in the intro\", \"for this channel\"), or covers something else; " +
  "a lesson about one part of the edit (the intro and its teasers, the outro, a title card, a 911 call, one effect) governs that part, so a general rule it departs from there is its exception, not a clash. " +
  "Flag only what an editor couldn't follow both of in the same place. " +
  "Read each line for its subject, the thing it governs, from the lesson it's in: two lines clash only when they govern the same thing. Lines that share words but not a subject never clash " +
  '(a title card\'s level against a date title\'s; "one song at a time, never two overlapping" against a crossfade from one bed into the next, which is a change of song, not two playing on). ' +
  "When the new lesson changes words in one that's there, read the words it puts in as part of that lesson, about what it's about. " +
  "Quote the clashing line exactly as the existing lesson has it, name that lesson, name the subject both govern in a few words, and say why in a few words. None: an empty list. " +
  "SCOPE IS A HARD LIMIT: when the person's words are given, the lesson may rephrase them as a rule but may cover no more moments, footage, text, sections, cases or channels than they named. " +
  'If they said "the case intros", the lesson governs the case intros alone — never the cases generally, in-case footage, all in-case subtitles, or the whole video; if they named one section, effect, speaker or moment, that limit must remain unmistakable in the lesson. ' +
  "Do not flag a lesson merely because the quote is terse or an attribution alone, and do not flag breadth the quote itself plainly asks for (all, every, always, throughout, the whole video). " +
  "In scope_problems, list broader-than-reason when the new or changed lesson itself drops a narrowing qualifier or otherwise covers more than the quote; list override-beyond-reason when it rewrites, contradicts or overrules an existing lesson over a wider scope than the quote permits. " +
  "A clearly narrow exception inside its own part is neither. For each scope problem, skill is the lesson the offending line is in (the new one's name or the existing lesson's), line quotes that lesson exactly, subject is what it governs, and why says in a few words how it passes the quote. None: an empty list.";

/** The model's ask, which tests replace. */
export const hooks = {
  ask: async (prompt: string): Promise<Record<string, unknown>> => {
    const claude = await import("./writer/claude.ts");
    return claude.structured("sonnet", SYSTEM, SCHEMA, prompt, undefined, "Claude sonnet checking a lesson against what's taught");
  },
};

/**
 * The lessons taught already (`known`) that `text`, kept as `name` for `reason`, contradicts, and where it reaches
 * past the person's words (#119). The one it replaces (same name) isn't asked about as another lesson. Null when it
 * couldn't be checked (no model now): the lesson is kept, and the agent says it wasn't.
 */
export async function review(name: string, text: string, known: readonly Skill[], whole?: string, reason?: string): Promise<Review | null> {
  const others = known.filter((one) => one.name !== name && one.text.trim() !== "");
  const quotedReason = typeof reason === "string" ? reason.trim() : "";
  const quote = quotedReason.length > 2_000 ? `${quotedReason.slice(0, 2_000)}…` : quotedReason;
  if (others.length === 0 && quote === "") return { conflicts: [], scope: [] };
  // A change: the lesson as it will read, and the words it puts in, which are what's checked.
  const given = whole === undefined || whole.trim() === text.trim() ? `The new lesson, "${name}":\n${text}` : `The new lesson, "${name}", as it will read whole after a change:\n${whole}\n\nThe words the change puts in it (check these):\n${text}`;
  const prompt = [
    given,
    ...(quote === "" ? [] : [`THE PERSON'S WORDS THIS IS KEPT FROM (its outer scope):\n${quote}`]),
    `The lessons it joins:\n${others.map((one) => `--- ${one.name}${one.note ? ` (${one.note})` : ""}\n${one.text}`).join("\n\n") || "(none)"}`,
  ].join("\n\n");
  try {
    const answer = await hooks.ask(prompt);
    const listed = Array.isArray(answer.conflicts) ? (answer.conflicts as Record<string, unknown>[]) : [];
    const byName = new Map(others.map((one) => [one.name, one.text]));
    const found = listed.flatMap((one) =>
      typeof one.skill === "string" && byName.has(one.skill) && typeof one.line === "string" && one.line.trim() !== ""
        ? [{ skill: one.skill, line: one.line.trim(), why: typeof one.why === "string" ? one.why.trim() : "", ...(typeof one.subject === "string" && one.subject.trim() !== "" ? { subject: one.subject.trim() } : {}) }]
        : [],
    );
    // A clash is only said with the line it clashes with as that lesson has it: one the
    // model wrote itself (or put in the wrong lesson) isn't shown to the person as quoted.
    const quoted = found.filter((one) => quotes(byName.get(one.skill) ?? "", one.line));
    if (quoted.length < found.length) diag.warn("teaching", `checking ${name}: ${found.length - quoted.length} clash(es) quoted a line its lesson doesn't have`);
    // Every clash it named misquoted: what it saw can't be shown, so it counts as unchecked.
    const conflicts = found.length > 0 && quoted.length === 0 ? null : quoted;

    const kinds = new Set(["broader-than-reason", "override-beyond-reason"]);
    const scoped = (Array.isArray(answer.scope_problems) ? (answer.scope_problems as Record<string, unknown>[]) : []).flatMap((one): ScopeProblem[] => {
      const kind = typeof one.kind === "string" && kinds.has(one.kind) ? (one.kind as ScopeProblem["kind"]) : null;
      const skill = typeof one.skill === "string" ? one.skill.trim() : "";
      const line = typeof one.line === "string" ? one.line.trim() : "";
      if (kind === null || skill === "" || line === "") return [];
      return [{ kind, skill, line, why: typeof one.why === "string" ? one.why.trim() : "", ...(typeof one.subject === "string" && one.subject.trim() !== "" ? { subject: one.subject.trim() } : {}) }];
    });
    // As a clash is, a scope problem is shown only with a line that's really in the lesson it's said to be in.
    const changedWhole = whole ?? text;
    const exact = scoped.filter((one) => (one.skill === name ? quotes(changedWhole, one.line) : quotes(byName.get(one.skill) ?? "", one.line)));
    if (exact.length < scoped.length) diag.warn("teaching", `checking ${name}: ${scoped.length - exact.length} scope problem(s) quoted a line their lesson doesn't have`);
    return { conflicts, scope: exact };
  } catch (error) {
    diag.warn("teaching", `checking ${name} against what's taught: ${diag.messageOf(error)}`);
    return null;
  }
}

/**
 * The lessons taught already (`known`) that `text`, kept as `name`, contradicts.
 * The one it replaces (same name) isn't asked about. Null when it couldn't be
 * checked (no model now): the lesson is kept, and the agent says it wasn't.
 */
export async function conflicts(name: string, text: string, known: readonly Skill[], whole?: string, reason?: string): Promise<Conflict[] | null> {
  return (await review(name, text, known, whole, reason))?.conflicts ?? null;
}

/** Whether `line` is in `text` as it's written, give or take case, spacing, quote marks and markdown, and an elision ("…") between its parts. */
export function quotes(text: string, line: string): boolean {
  const plain = (words: string) => words.toLowerCase().replace(/[*_`"'\u2018\u2019\u201c\u201d]/g, "").replace(/\s+/g, " ").trim();
  const whole = plain(text);
  const parts = line.split(/\.\.\.|\u2026/).map(plain).filter((part) => part !== "");
  if (parts.length === 0) return false;
  let from = 0;
  for (const part of parts) {
    const at = whole.indexOf(part, from);
    if (at < 0) return false;
    from = at + part.length;
  }
  return true;
}

/** A lesson not kept for what it contradicts: its message is what the agent is told (`refusal`). */
export class Clash extends Error {
  /** `putAway`: the asking agent's tool for putting a lesson away (a lane's agent has forget, the edit's archive_in_library). */
  constructor(readonly conflicts: readonly Conflict[], putAway = "archive_in_library") {
    super(refusal(conflicts, putAway));
  }
}

/** The clashes in a line or two each, for a person to read (Script mode, which keeps a lesson without asking back). */
export function plainly(found: readonly Conflict[]): string {
  return found.map((one) => `"${one.line}" (${one.skill}${one.subject ? `, on ${one.subject}` : ""})`).join("; ");
}

/** What the agent is told when the lesson isn't kept for its conflicts: what clashes, and what to do. */
export function refusal(found: readonly Conflict[], putAway = "archive_in_library"): string {
  return (
    `Not kept yet: it contradicts what's taught already:\n${found.map((one) => `- ${one.skill}: "${one.line}"${why(one)}`).join("\n")}\n` +
    "Tell the person, quoting both in a line each, and ask which holds, in one short question. " +
    `Keep it only once they answer: remember it again with settled (their words), then change the other to match (remember it with change on just that line, or ${putAway} if it all goes), so the two never stand together. ` +
    "If they say the old one holds, don't keep the new one."
  );
}

/** A clash's reason as it's said: " (on <subject>: <why>)", or the part of that it has. */
function why(one: Conflict | ScopeProblem): string {
  const said = [one.subject ? `on ${one.subject}` : "", one.why].filter((part) => part !== "").join(": ");
  return said === "" ? "" : ` (${said})`;
}

/** The scope problems in a line each. */
function scopeLines(found: readonly ScopeProblem[]): string {
  const kind = (one: ScopeProblem) => (one.kind === "broader-than-reason" ? "wider than the quote" : "overrides another lesson beyond the quote");
  return found.map((one) => `- ${one.skill}, ${kind(one)}: "${one.line}"${why(one)}`).join("\n");
}

/** What the agent is told when a lesson reaches past the person's words (#119). */
export function scopeRefusal(found: readonly ScopeProblem[], action: "kept" | "drafted" = "kept"): string {
  return (
    `Not ${action} yet: it reaches past the person's words:\n${scopeLines(found)}\n` +
    'Keep the quote\'s limits exactly (if they said "the case intros", the lesson says the case intros — never the cases generally or all in-case subtitles). ' +
    (action === "drafted"
      ? "Rewrite the draft inside those limits, or ask the person whether they mean the wider rule first."
      : "Show the person the exact wording before any wider rule or change to another lesson; only once they say yes to that wording, remember it again with settled (their yes). Otherwise rewrite it inside the quote.")
  );
}

/** What the agent is told when a lesson both reaches past the person's words and contradicts what's taught: one question must settle both before it is kept. */
export function scopeClashRefusal(scope: readonly ScopeProblem[], clashes: readonly Conflict[], putAway = "archive_in_library"): string {
  return (
    `Not kept yet: it reaches past the person's words:\n${scopeLines(scope)}\n` +
    `It also contradicts what's taught already:\n${clashes.map((one) => `- ${one.skill}: "${one.line}"${why(one)}`).join("\n")}\n` +
    'Keep the quote\'s limits exactly. Ask the person one short question that settles both: whether they mean the exact wider wording, and which lesson holds where they conflict. ' +
    `Only once they answer both, remember it again with settled (their words), then change the other lesson to match (remember it with change on just that line, or ${putAway} if it all goes).`
  );
}

/** A dry run's word on scope: none, or each problem with its line and why. */
export function scopeDryLine(found: readonly ScopeProblem[]): string {
  if (found.length === 0) return "inside the person's words";
  return `would not be kept as it stands:\n${found.map((one) => `- ${one.skill}, ${one.kind === "broader-than-reason" ? "wider than the quote" : "overrides another lesson beyond the quote"}: "${one.line}"${why(one)}`).join("\n")}`;
}

/** A dry run's word on clashes (teaching.ts `dryRun`): none, couldn't be checked, or each with its line and why. */
export function dryLine(found: readonly Conflict[] | null): string {
  if (found === null) return "couldn't be checked just now";
  if (found.length === 0) return "none";
  return `would not be kept as it stands:\n${found.map((one) => `- ${one.skill}: "${one.line}"${why(one)}`).join("\n")}\n(keeping it anyway needs settled: the person's answer on which holds)`;
}

/** The line a kept lesson's answer ends with when it couldn't be checked. */
export const UNCHECKED = " It couldn't be checked against what's taught just now: if it might clash with a lesson there, say so to the person.";
