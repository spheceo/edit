// A nightly's notes for the team: two lines at the top of its GitHub
// pre-release saying what changed since the build before, then every change,
// grouped by the plan item its message ends by naming ("(Nov 8 audit, item G)"),
// or by the issue it ends by naming ("(#127)"), each by its first clause. `just nightly`
// prints them before it tags; release.yml's prepare writes them as the body.
//
//   bun scripts/nightly-notes.ts <previous tag or ""> <ref> [why it was forced]

import { join } from "node:path";

const ROOT = join(import.meta.dir, "../..");

/** A commit message's first clause: up to its first colon, semicolon, bracket or full stop, at most 140 characters. */
export function firstClause(subject: string): string {
  const cut = subject.search(/: |; | \(| — |\. /);
  let clause = (cut > 0 ? subject.slice(0, cut) : subject).trim().replace(/[.:;,]$/, "");
  if (clause.length > 140) clause = `${clause.slice(0, clause.lastIndexOf(" ", 137))}…`;
  return clause;
}

/** The plan item a message ends by naming ("(Nov 8 audit, item G)"), or null. */
export function planItem(subject: string): { plan: string; item: string } | null {
  const found = /\(([^()]*?),? item ([A-Z])\)\s*$/.exec(subject);
  return found === null ? null : { plan: found[1]!.trim(), item: found[2]! };
}

/** The issues' tail a message ends with: "(#127)", "(#127, #128)", "(#133 #134)" or "(#175) (#184)" (#177). */
const ISSUES_TAIL = /(?:\s*\((?:#\d+[,\s]*)+\))+\s*$/;

/** Every issue a message ends by naming, in order; empty when it names none. */
export function issueRefs(subject: string): string[] {
  const found = ISSUES_TAIL.exec(subject);
  return found === null ? [] : [...new Set(found[0].match(/#\d+/g) ?? [])];
}

/** The first issue a message ends by naming, or null. */
export function issueRef(subject: string): string | null {
  return issueRefs(subject)[0] ?? null;
}

/**
 * What a commit is grouped under: its plan item when it has one, else each issue it names, so a fix for several
 * issues is found under every one of them (#177: "(#133 #134)" was filed under "others").
 */
export function groupsOf(subject: string): { keys: string[]; strip: RegExp } | null {
  const plan = planItem(subject);
  if (plan !== null) return { keys: [`${plan.plan}, item ${plan.item}`], strip: /\s*\([^()]*item [A-Z]\)\s*$/ };
  const issues = issueRefs(subject);
  return issues.length === 0 ? null : { keys: issues, strip: ISSUES_TAIL };
}

/** What a commit is grouped under first. */
export function groupOf(subject: string): { key: string; strip: RegExp } | null {
  const found = groupsOf(subject);
  return found === null ? null : { key: found.keys[0]!, strip: found.strip };
}

export interface Change {
  subject: string;
}

/**
 * The changes without those taken back in the same range: a commit and its `Revert "<subject>"` both go (Dec 19:
 * nightly-150's note listed the Home redesign beside its revert, as though it had shipped).
 */
export function withoutReverted(changes: Change[]): Change[] {
  const kept = [...changes];
  for (const revert of changes) {
    const found = /^Revert "(.*)"$/.exec(revert.subject);
    if (found === null) continue;
    const at = kept.findIndex((change) => change.subject === found[1]);
    const self = kept.indexOf(revert);
    if (at < 0 || self < 0) continue;
    kept.splice(Math.max(at, self), 1);
    kept.splice(Math.min(at, self), 1);
  }
  return kept;
}

/** The notes: the two-line note, then the changes by group. */
export function notes(previous: string, given: Change[], forced: string): string {
  const changes = withoutReverted(given);
  const groups = new Map<string, { title: string; clauses: string[] }>();
  const others: string[] = [];
  for (const { subject } of changes) {
    const found = groupsOf(subject);
    if (found === null) {
      others.push(firstClause(subject));
      continue;
    }
    for (const key of found.keys) {
      const group = groups.get(key) ?? { title: key, clauses: [] };
      group.clauses.push(firstClause(subject.replace(found.strip, "")));
      groups.set(key, group);
    }
  }
  const since = previous === "" ? "" : ` since ${previous}`;
  const count = `${changes.length} change${changes.length === 1 ? "" : "s"}${since}`;
  const parts = [...groups.values()].sort((a, b) => b.clauses.length - a.clauses.length).map((group) => `${group.title} ×${group.clauses.length}`);
  if (others.length > 0) parts.push(`${others.length} other${others.length === 1 ? "" : "s"}`);
  const first = changes.length === 0 ? "Nothing changed since the build before." : `**${count}:** ${parts.join(", ")}.`;
  // The second line: the newest change of each group, then the others, as far as a line goes.
  const picks = [...new Set([...groups.values()].map((group) => group.clauses[0]!)), ...others];
  let second = "";
  for (const [index, pick] of picks.entries()) {
    const next = second === "" ? pick : `${second}; ${pick}`;
    if (next.length > 320 && second !== "") {
      second += `; and ${picks.length - index} more`;
      break;
    }
    second = next;
  }
  const lines = [first];
  if (second !== "") lines.push(`${second}.`);
  if (forced !== "") lines.push("", `*Shipped within 20 hours of the nightly before: ${forced}*`);
  for (const group of groups.values()) lines.push("", `### ${group.title}`, ...group.clauses.map((clause) => `- ${clause}`));
  if (others.length > 0) lines.push("", groups.size > 0 ? "### Other changes" : "### Changes", ...others.map((clause) => `- ${clause}`));
  return lines.join("\n");
}

if (import.meta.main) {
  const [previous = "", ref = "HEAD", forced = ""] = process.argv.slice(2);
  const range = previous === "" ? ref : `${previous}..${ref}`;
  const log = Bun.spawnSync(["git", "log", "--no-merges", "--format=%s", range], { cwd: ROOT });
  if (log.exitCode !== 0) throw new Error(`git log ${range}: ${log.stderr.toString()}`);
  const subjects = log.stdout.toString().split("\n").filter((line) => line.trim() !== "");
  console.log(notes(previous, subjects.map((subject) => ({ subject })), forced));
}
