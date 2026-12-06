/**
 * Convex document ids (D1_REWRITE.md, "IDs"): D1 keeps every row under its
 * Convex `_id`, and gives a new row a Convex id too, so the way back imports
 * it unchanged (a review note's id is in feedback links; a body's `_storage` id
 * is in its project's row).
 *
 * An id is base32 (Crockford's alphabet, lower case, no padding) of the
 * table's number as a varint (LEB128), 16 bytes of its own, and a
 * Fletcher-16 checksum of those (mod 256, its first sum first): what every id
 * in the snapshots decodes to (`decode` checks it).
 *
 * A new one is 16 random bytes under the table's number. It can't collide
 * with Convex's: D1 gives none until after the switch, when every id Convex
 * gave is in D1 and Convex is frozen for good, and each table's primary key
 * refuses a repeat (`newId`'s callers insert, never upsert).
 */

const ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz";

function varint(n: number): number[] {
  const out: number[] = [];
  do {
    let byte = n & 0x7f;
    n = Math.floor(n / 128);
    if (n > 0) byte |= 0x80;
    out.push(byte);
  } while (n > 0);
  return out;
}

function checksum(bytes: number[]): [number, number] {
  let a = 0;
  let b = 0;
  for (const byte of bytes) {
    a = (a + byte) % 256;
    b = (b + a) % 256;
  }
  return [a, b];
}

function base32(bytes: number[]): string {
  let out = "";
  let bits = 0;
  let value = 0;
  for (const byte of bytes) {
    value = ((value << 8) | byte) & 0xffff;
    bits += 8;
    while (bits >= 5) {
      out += ALPHABET[(value >> (bits - 5)) & 31];
      bits -= 5;
    }
  }
  if (bits > 0) out += ALPHABET[(value << (5 - bits)) & 31];
  return out;
}

/** An id for table number `table` with these 16 bytes. */
export function encode(table: number, internal: Uint8Array): string {
  if (internal.length !== 16) throw new Error("An id's own part is 16 bytes.");
  const body = [...varint(table), ...internal];
  return base32([...body, ...checksum(body)]);
}

/** A Convex id's table number and own bytes, or null when it isn't one (a bad character, length or checksum). */
export function decode(id: string): { table: number; internal: Uint8Array } | null {
  if (id.length < 31 || id.length > 37) return null;
  const bytes: number[] = [];
  let bits = 0;
  let value = 0;
  for (const char of id) {
    const digit = ALPHABET.indexOf(char);
    if (digit < 0) return null;
    value = ((value << 5) | digit) & 0xffff;
    bits += 5;
    if (bits >= 8) {
      bytes.push((value >> (bits - 8)) & 255);
      bits -= 8;
    }
  }
  if ((value & ((1 << bits) - 1)) !== 0) return null;
  let table = 0;
  let at = 0;
  for (let shift = 1; ; shift *= 128) {
    if (at >= bytes.length || at > 4) return null;
    const byte = bytes[at++]!;
    table += (byte & 0x7f) * shift;
    if ((byte & 0x80) === 0) break;
  }
  if (bytes.length !== at + 18) return null;
  const body = bytes.slice(0, at + 16);
  const [a, b] = checksum(body);
  if (bytes[at + 16] !== a || bytes[at + 17] !== b) return null;
  return { table, internal: new Uint8Array(bytes.slice(at, at + 16)) };
}

/** A new id in table number `table`. */
export function newId(table: number): string {
  return encode(table, crypto.getRandomValues(new Uint8Array(16)));
}
