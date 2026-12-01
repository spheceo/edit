// Short project ids for the `edit` command: five lowercase base32 letters of the SHA-256 of a project's id
// (`p1794436996566-38` → `k3x9a`), the same on every machine, so `edit project k3x` works anywhere. Anything that
// takes a project accepts its full id, its short id, a unique prefix of either of three letters or more, or a link
// to it (`…/p/<id>`); more than one match is an ambiguity the caller lists.

import { createHash } from "node:crypto";

const ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";

/** The project's short id: the first 25 bits of SHA-256(id), as five base32 letters. */
export function shortId(id: string): string {
  const bytes = createHash("sha256").update(id).digest();
  const bits = (bytes[0]! << 24) | (bytes[1]! << 16) | (bytes[2]! << 8) | bytes[3]!;
  let out = "";
  for (let at = 0; at < 5; at++) out += ALPHABET[(bits >>> (27 - at * 5)) & 31];
  return out;
}

/** The project id a link names (`http://127.0.0.1:7700/p/<id>`, or `/p/<id>`), or null. */
export function idOfLink(text: string): string | null {
  const found = /(?:^|\/)p\/([^/?#\s]+)/u.exec(text);
  return found === null ? null : decodeURIComponent(found[1]!);
}

/**
 * The projects `query` names: the one whose full id or short id it is (or a link's), else every one whose id or short
 * id starts with it (three letters or more). Empty when none does; more than one is ambiguous.
 */
export function matchProjects<T extends { id: string }>(query: string, projects: readonly T[]): T[] {
  const wanted = (idOfLink(query) ?? query).trim();
  if (wanted === "") return [];
  const exact = projects.filter((project) => project.id === wanted);
  if (exact.length > 0) return exact;
  const lower = wanted.toLowerCase();
  const short = projects.filter((project) => shortId(project.id) === lower);
  if (short.length > 0) return short;
  if (wanted.length < 3) return [];
  return projects.filter((project) => project.id.startsWith(wanted) || shortId(project.id).startsWith(lower));
}
