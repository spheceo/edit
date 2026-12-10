// The case's names for the transcriber (Scribe's keyterms), listed by Edit's
// names.ts from what was saved for this script: its articles and case files
// (the research), then its narration and notes once written. Kept in the
// script's `names.json`, so they're asked again only when the sources change.

import type { Script } from "@edit/types/writer";

import { namesFor, type Source } from "../names.ts";
import { join } from "../paths.ts";
import { withDocuments } from "./casefiles.ts";
import * as research from "./research.ts";

/** What was saved for this case to read names from. */
export function sources(dir: string, script: Script): Source[] {
  const found = withDocuments(dir, research.load(dir) ?? { articles: [], queries: [], at: 0 });
  // A compilation's titles often carry the right spelling before any article does; the listing prefers them.
  const out: Source[] = (script.parts ?? [])
    .filter((part) => part.title.trim() !== "")
    .map((part, index) => ({ title: `Video ${index + 1} title: ${part.title}`, text: part.title }));
  out.push(
    ...found.articles
      .map((article) => ({ title: article.title, text: `${article.summary}\n${article.facts.join("\n")}` }))
      .filter((source) => source.text.trim() !== ""),
  );
  const narration = script.clips.flatMap((clip) => [...(clip.narration === undefined ? [] : [clip.narration]), ...(clip.notes ?? []).map((note) => note.text)]).join("\n");
  if ([...narration.trim()].length >= 40) out.push({ title: "The script", text: narration.trim() });
  return out;
}

/** The case's names (at most 100); a failure keeps the names listed before. */
export function caseNames(dir: string, script: Script): Promise<string[]> {
  return namesFor(script.id, script.title, sources(dir, script), join(dir, "names.json"));
}

/** A first name close enough to the case's spelling to be the same person misheard, never a relative or detective. */
function closeEnough(given: string, right: string): boolean {
  if (given.toLowerCase() === right.toLowerCase()) return false;
  const a = given.toLowerCase().replace(/[^\p{L}]/gu, "");
  const b = right.toLowerCase().replace(/[^\p{L}]/gu, "");
  if (a === "" || b === "" || Math.abs(a.length - b.length) > 2) return false;
  // Levenshtein, but only to two: two letters out is already as much as a misheard first name gets.
  let row = Array.from({ length: b.length + 1 }, (_, index) => index);
  for (let i = 1; i <= a.length; i++) {
    const next = [i];
    for (let j = 1; j <= b.length; j++) {
      next[j] = Math.min(row[j]! + 1, next[j - 1]! + 1, row[j - 1]! + (a[i - 1] === b[j - 1] ? 0 : 1));
    }
    row = next;
  }
  return row[b.length]! <= 2;
}

const escaped = (text: string): string => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/**
 * One spelling of each person in `text`, as the case's own names spell them (`names`, already preferred from its
 * titles and reports). A first name plus the same surname within two edits of the right first name is a mishearing
 * of that person ("Darrel Burton" for "Darrell Burton") and is rewritten; anything further is only flagged, never
 * guessed. Returns the text, the replacements made, and same-surname forms left for the producer to check.
 */
export function oneSpelling(text: string, names: readonly string[]): { text: string; fixed: string[]; variants: string[] } {
  const people = names
    .map((name) => name.trim().split(/\s+/u))
    .filter((words) => words.length >= 2)
    // Middle names and initials are sources' detail; narration's ordinary form is first and surname.
    .map((words) => ({ first: words[0]!, surname: words.at(-1)!, full: `${words[0]!} ${words.at(-1)!}` }));
  const chosen = new Map<string, { first: string; surname: string; full: string }>();
  for (const person of people) {
    const key = person.surname.toLowerCase();
    if (!chosen.has(key)) chosen.set(key, person);
  }
  let out = text;
  const fixed = new Map<string, string>();
  const variants = new Map<string, string>();
  for (const person of chosen.values()) {
    const form = new RegExp(`\\b(\\p{Lu}[\\p{L}'’-]*)\\s+${escaped(person.surname)}\\b`, "gu");
    out = out.replace(form, (whole, given: string) => {
      if (given.toLowerCase() === person.first.toLowerCase()) return whole;
      // "Detective Burton" is a role plus surname, not another spelling of the person's first name.
      if (/^(detective|officer|deputy|sheriff|sergeant|lieutenant|captain|judge|prosecutor|attorney|lawyer|doctor|mr|ms|mrs)$/iu.test(given)) return whole;
      const seen = `${given} ${person.surname}`;
      if (closeEnough(given, person.first)) {
        fixed.set(`${seen}\0${person.full}`, seen);
        return person.full;
      }
      variants.set(seen.toLowerCase(), seen);
      return whole;
    });
  }
  // Ones already fixed aren't variants to check.
  for (const key of [...fixed.keys()].map((pair) => pair.split("\0")[0]!.toLowerCase())) variants.delete(key);
  return { text: out, fixed: [...fixed.keys()].map((pair) => pair.split("\0").join(" → ")), variants: [...variants.values()] };
}
