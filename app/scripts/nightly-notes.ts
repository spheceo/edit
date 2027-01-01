// A nightly's notes for the team: two lines at the top of its GitHub
// pre-release saying what changed since the build before, then every change,
// grouped by the plan item its message ends by naming ("(Nov 8 audit, item G)"),
// or by the issue it ends by naming ("(#127)"), each by its first clause. `just nightly`
// prints them before it tags; release.yml's prepare writes them as the body.
//
// The repo is public, so the notes name nobody on the team and no computer's private address (`withoutNames`): a
// teammate's Mac, not whose. The names themselves are the GitHub Actions secret TEAM_NAMES, one a line, since a
// list here would publish them. For a new teammate, set the whole list again (`gh secret set TEAM_NAMES < file`):
// it can't be read back, and setting it replaces it. Without it (`just nightly` printing them here) only "<Name>'s
// Mac" and private addresses are caught. Commit messages and tags stay as written.
//
//   bun scripts/nightly-notes.ts <previous tag or ""> <ref> [why it was forced]

import { execFileSync } from "node:child_process";
import { join } from "node:path";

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

/** Whose Mac isn't a person's: CI's, or nobody's at all. */
const NOT_PEOPLE = new Set(["CI", "Check", "GitHub", "Edit", "Apple", "Anyone", "Someone", "Everyone", "Nobody", "Today"]);

/** `text` with each of `names`, and anyone else named as a computer's owner, as "a teammate", and no private address. */
export function withoutNames(text: string, names: string[]): string {
  const people = names.map((name) => name.trim()).filter((name) => name !== "").sort((a, b) => b.length - a.length);
  let out = text.replace(/\b[\w-]+\.tail[0-9a-f]+\.ts\.net(?::\d+)?/g, "a private address");
  for (const name of people) out = out.replace(new RegExp(`(?<![\\w-])${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![\\w-])`, "gi"), "a teammate");
  out = out.replace(/\b([A-Z][A-Za-z]+)(?='s (?:\w+ )?(?:i?Mac|MacBook|laptop|computer|machine|PC|i?[Pp]hone)\b)/g, (name) => (NOT_PEOPLE.has(name) ? name : "a teammate"));
  out = out.replace(/a teammate(?: and a teammate)+/g, "teammates");
  return out.replace(/^(?:a teammate|teammates)/, (start) => start[0]!.toUpperCase() + start.slice(1));
}

export interface Change {
  subject: string;
}

/** Each message's first line, from `git log -z --format=%B`. Git's own %s runs on into the body when no line is left blank. */
export function changesIn(log: string): Change[] {
  return log.split("\0").map((message) => ({ subject: message.trim().split("\n")[0]!.trim() })).filter(({ subject }) => subject !== "");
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

/** The notes: the two-line note, then the changes by group, naming none of `names`. */
export function notes(previous: string, given: Change[], why: string, names: string[] = []): string {
  const changes = withoutReverted(given).map(({ subject }) => ({ subject: withoutNames(subject, names) }));
  const forced = withoutNames(why, names);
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
  const root = join(import.meta.dirname, "../..");
  const names = (process.env.TEAM_NAMES ?? "").split("\n");
  const range = previous === "" ? ref : `${previous}..${ref}`;
  const log = execFileSync("git", ["log", "--no-merges", "-z", "--format=%B", range], { cwd: root, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
  console.log(notes(previous, changesIn(log), forced, names));
}
