// What changed in Edit from one build to another, for a bot (get_changelog, and what update_computer answers with):
// the notes of its releases on GitHub, github.com/spheceo/edit, which anyone can read. `scripts/nightly-notes.ts`
// writes them, a line a change, under the issues they were for.
//
// Read with this relay's key when it's taken, since GitHub counts what comes without one by address and a Worker's is
// shared; without it otherwise. A release still a draft is nobody's to install, so it's left out.

import { isObject } from "../http";
import { Refused, type Send } from "./computers";
import type { BotsEnv } from "./events";

const RELEASES = "https://api.github.com/repos/spheceo/edit/releases";
const PAGE = 100;
/** Pages read to find a build: the last 500. */
const PAGES = 5;
/** Letters of changes told at once, though never less than a whole build: about 200 changes. */
const ENOUGH = 20_000;

export const ALL_RELEASES = "https://github.com/spheceo/edit/releases";

interface Release {
  build: string;
  at: string;
  body: string;
  link: string;
}

export interface Changelog {
  builds: { build: string; released: string; changes: string[]; link: string }[];
  note?: string;
}

/** A release's changes, one each, with the issues each was for: "Pasted links come in again (#92)". */
export function changesOf(body: string): string[] {
  const notes = body.replace(/\r/gu, "").split(/\n---+\s*(?:\n|$)/u)[0];
  // What's above the first heading sums them up, or, in the oldest notes, there is no heading.
  const heading = notes.search(/^### /mu);
  const found = new Map<string, string[]>();
  let issue: string | null = null;
  for (const line of notes.slice(Math.max(0, heading)).split("\n")) {
    if (line.startsWith("### ")) issue = /^### (#\d+)\s*$/u.exec(line)?.[1] ?? null;
    const change = /^[-*] (.+)$/u.exec(line)?.[1].trim();
    if (change === undefined) continue;
    const issues = found.get(change) ?? [];
    if (issue !== null) issues.push(issue);
    found.set(change, issues);
  }
  return [...found].map(([change, issues]) => (issues.length === 0 ? change : `${change} (${issues.join(", ")})`));
}

async function page(env: BotsEnv, send: Send, number: number): Promise<Release[]> {
  const read = (key: string | undefined) =>
    send(`${RELEASES}?per_page=${PAGE}&page=${number}`, {
      headers: { accept: "application/vnd.github+json", "x-github-api-version": "2022-11-28", "user-agent": "edit-relay", ...(key ? { authorization: `Bearer ${key}` } : {}) },
      signal: AbortSignal.timeout(10_000),
    });
  const failed = () => new Refused(`GitHub, where Edit's release notes are, didn't answer just now. Try again in a minute, or open ${ALL_RELEASES}.`);
  try {
    let answer = await read(env.GITHUB_ISSUES_TOKEN);
    if (!answer.ok && env.GITHUB_ISSUES_TOKEN) answer = await read(undefined);
    if (!answer.ok) {
      console.error(JSON.stringify({ route: "bots/releases", github: answer.status }));
      throw failed();
    }
    const all: unknown = await answer.json();
    return (Array.isArray(all) ? all.filter(isObject) : []).flatMap((one) =>
      one.draft === true || typeof one.tag_name !== "string" || typeof one.published_at !== "string" ? [] : [{ build: one.tag_name, at: one.published_at, body: typeof one.body === "string" ? one.body : "", link: String(one.html_url) }],
    );
  } catch (error) {
    if (error instanceof Refused) throw error;
    console.error(JSON.stringify({ route: "bots/releases", github: error instanceof Error ? error.message : String(error) }));
    throw failed();
  }
}

/** A build as a person writes it: "nightly-159", "159", "v1.2.0" or "1.2.0". */
const same = (build: string, given: string) => {
  const wanted = given.toLowerCase();
  return build === wanted || build === `v${wanted}` || (/^\d+$/u.test(wanted) && build === `nightly-${wanted}`);
};

/** `to`'s changes (the latest build when null), and with `from` those of every build after it up to `to`, newest first. */
export async function changelog(env: BotsEnv, send: Send, from: string | null, to: string | null): Promise<Changelog> {
  const all: Release[] = [];
  const has = (build: string | null) => build === null || all.some((one) => same(one.build, build));
  for (let number = 1; number <= PAGES; number++) {
    // Drafts are left out of a page, so a short one isn't the last: only an empty one is.
    const more = await page(env, send, number);
    all.push(...more);
    if (more.length === 0 || (has(from) && has(to))) break;
  }
  all.sort((a, b) => (a.at < b.at ? 1 : -1));
  const place = (build: string) => {
    const at = all.findIndex((one) => same(one.build, build));
    if (at < 0) throw new Refused(`There's no released build called ${build}. The latest is ${all[0]?.build ?? "not known"}; all of them are at ${ALL_RELEASES}.`);
    return at;
  };
  if (all.length === 0) return { builds: [], note: "Nothing has been released yet." };
  const newest = to === null ? 0 : place(to);
  const oldest = from === null ? newest + 1 : place(from);
  if (oldest < newest) throw new Refused(`${all[oldest].build} is newer than ${all[newest].build}: swap from and to.`);
  if (oldest === newest) return { builds: [], note: "That's the same build: nothing changed." };
  const builds: Changelog["builds"] = [];
  let letters = 0;
  for (const one of all.slice(newest, oldest)) {
    const changes = changesOf(one.body);
    letters += changes.join("").length;
    if (builds.length > 0 && letters > ENOUGH) return { builds, note: `${oldest - newest - builds.length} older builds are left out. For those, ask again with to: ${one.build}.` };
    builds.push({ build: one.build, released: one.at, changes, link: one.link });
  }
  return { builds };
}
