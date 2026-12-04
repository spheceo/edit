// broll names the files it makes with Rust's DefaultHasher, so files made
// before stay valid; these values were printed by the Rust (rustc 1.99).

import { expect, test } from "bun:test";

import { fingerprint, siphash } from "../src/hash.ts";

test("fingerprints are the ones files were named by", () => {
  expect(fingerprint([])).toBe("a762150c532c");
  expect(fingerprint([""])).toBe("6ea523c53def");
  expect(fingerprint(["a"])).toBe("50b9a4f0e9f3");
  expect(fingerprint(["hello", "world"])).toBe("64f714dbd2bb");
  expect(
    fingerprint([
      "bounded-optical-flow-v2",
      "0123456789abcdef",
      "1920x1080",
      "/Users/x/media/clip one.mp4",
      "12.3400",
      "3.1250",
      "0.5000",
      "30",
    ]),
  ).toBe("e8493527cd6b");
  const long = Array.from({ length: 300 }, (_, i) => String.fromCharCode(97 + (i % 26))).join("");
  expect(fingerprint([long, "é✓🎬"])).toBe("e9aa258d38ed");
});

test("siphash 2-4 matches the reference vector", () => {
  // The SipHash paper's key 00..0f and the empty message.
  const key = Buffer.from(Array.from({ length: 16 }, (_, i) => i));
  expect(siphash(new Uint8Array(0), key.readBigUInt64LE(0), key.readBigUInt64LE(8), 2, 4).toString(16)).toBe(
    "726fdb47dd0e0e31",
  );
});

/** The BigInt SipHash hash.ts had until Dec 4, kept as the reference its 32-bit halves are checked against. */
function referenceSiphash(bytes: Uint8Array, k0: bigint, k1: bigint, c: number, d: number): bigint {
  const MASK = (1n << 64n) - 1n;
  const rotl = (value: bigint, bits: bigint) => ((value << bits) | (value >> (64n - bits))) & MASK;
  let v0 = k0 ^ 0x736f6d6570736575n;
  let v1 = k1 ^ 0x646f72616e646f6dn;
  let v2 = k0 ^ 0x6c7967656e657261n;
  let v3 = k1 ^ 0x7465646279746573n;
  const round = () => {
    v0 = (v0 + v1) & MASK;
    v1 = rotl(v1, 13n) ^ v0;
    v0 = rotl(v0, 32n);
    v2 = (v2 + v3) & MASK;
    v3 = rotl(v3, 16n) ^ v2;
    v0 = (v0 + v3) & MASK;
    v3 = rotl(v3, 21n) ^ v0;
    v2 = (v2 + v1) & MASK;
    v1 = rotl(v1, 17n) ^ v2;
    v2 = rotl(v2, 32n);
  };
  const whole = bytes.length - (bytes.length % 8);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  for (let at = 0; at < whole; at += 8) {
    const m = view.getBigUint64(at, true);
    v3 ^= m;
    for (let i = 0; i < c; i++) round();
    v0 ^= m;
  }
  let last = BigInt(bytes.length & 0xff) << 56n;
  for (let i = 0; i < bytes.length % 8; i++) last |= BigInt(bytes[whole + i]!) << BigInt(8 * i);
  v3 ^= last;
  for (let i = 0; i < c; i++) round();
  v0 ^= last;
  v2 ^= 0xffn;
  for (let i = 0; i < d; i++) round();
  return (v0 ^ v1 ^ v2 ^ v3) & MASK;
}

test("siphash in 32-bit halves gives the BigInt one's every value, at every length and key", () => {
  let seed = 7;
  const next = () => (seed = (seed * 1103515245 + 12345) >>> 0);
  for (let length = 0; length < 300; length++) {
    const bytes = Uint8Array.from({ length }, () => next() & 0xff);
    const k0 = (BigInt(next()) << 32n) | BigInt(next());
    const k1 = (BigInt(next()) << 32n) | BigInt(next());
    expect(siphash(bytes)).toBe(referenceSiphash(bytes, 0n, 0n, 1, 3));
    expect(siphash(bytes, k0, k1, 2, 4)).toBe(referenceSiphash(bytes, k0, k1, 2, 4));
  }
});
