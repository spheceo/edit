// STUB (agent 2, for agent 1's short_id.ts): the owner's version replaces it on merge.
// A short id: 5 lowercase base32 characters of SHA-256 of the long id.

import { createHash } from "node:crypto";

const ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";

export function shortId(id: string): string {
  const bytes = createHash("sha256").update(id).digest();
  let bits = 0;
  let value = 0;
  let out = "";
  for (const byte of bytes) {
    value = ((value << 8) | byte) & 0xffff;
    bits += 8;
    while (bits >= 5 && out.length < 5) {
      out += ALPHABET[(value >>> (bits - 5)) & 31];
      bits -= 5;
    }
    if (out.length === 5) break;
  }
  return out;
}

export function matchProjects<T extends { id: string; name: string }>(query: string, projects: T[]): T[] {
  const q = query.toLowerCase();
  const exact = projects.filter((p) => p.id === query || shortId(p.id) === q);
  if (exact.length > 0) return exact;
  return q.length >= 3 ? projects.filter((p) => shortId(p.id).startsWith(q) || p.id.startsWith(query)) : [];
}
