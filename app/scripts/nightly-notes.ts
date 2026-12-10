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

/** The issue a message ends by naming ("(#127)" or "(#127, #128)"), or null. The first is its group. */
export function issueRef(subject: string): string | null {
  const found = /\((?:#\d+(?:,\s*)?)+\)\s*$/.exec(subject);
  return found === null ? null : (/#\d+/.exec(found[0])?.[0] ?? null);
}

/** What a commit is grouped under: its plan item when it has one, else its issue. */
export function groupOf(subject: string): { key: string; strip: RegExp } | null {
  const plan = planItem(subject);
  if (plan !== null) return { key: `${plan.plan}, item ${plan.item}`, strip: /\s*\([^()]*item [A-Z]\)\s*$/ };
  const issue = issueRef(subject);
  return issue === null ? null : { key: issue, strip: /\s*\((?:#\d+(?:,\s*)?)+\)\s*$/ };
}

export interface Change {
  subject: string;
}

/** The notes: the two-line note, then the changes by group. */
export function notes(previous: string, changes: Change[], forced: string): string {
  const groups = new Map<string, { title: string; clauses: string[] }>();
  const others: string[] = [];
  for (const { subject } of changes) {
    const found = groupOf(subject);
    if (found === null) {
      others.push(firstClause(subject));
      continue;
    }
    const group = groups.get(found.key) ?? { title: found.key, clauses: [] };
    group.clauses.push(firstClause(subject.replace(found.strip, "")));
    groups.set(found.key, group);
  }
  const since = previous === "" ? "" : ` since ${previous}`;
  const count = `${changes.length} change${changes.length === 1 ? "" : "s"}${since}`;
  const parts = [...groups.values()].sort((a, b) => b.clauses.length - a.clauses.length).map((group) => `${group.title} ×${group.clauses.length}`);
  if (others.length > 0) parts.push(`${others.length} other${others.length === 1 ? "" : "s"}`);
  const first = changes.length === 0 ? "Nothing changed since the build before." : `**${count}:** ${parts.join(", ")}.`;
  // The second line: the newest change of each group, then the others, as far as a line goes.
  const picks = [...[...groups.values()].map((group) => group.clauses[0]!), ...others];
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
