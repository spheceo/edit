// The short names broll gives the files it makes (`fingerprint`): Rust's
// `DefaultHasher` (SipHash-1-3, keys 0 and 0) over each part as `str::hash`
// feeds it (its UTF-8 bytes, then 0xff), the low 48 bits in hex. The files
// already on disk (stills, smoothed shots, map renders) are named this way, so
// the same inputs must give the same name here or they're made again. It's
// not a cache key of the media cache (those stay native: `mediaKey`), only a
// file name; `hash.test.ts` pins it to values the Rust code printed.
//
// Like the Rust, it changes if Rust's DefaultHasher ever does (pinned toolchain).

// SipHash's 64-bit words are kept as two 32-bit halves: with BigInt, every add, rotate and xor allocated, and
// effects.ts fingerprints each effect's whole runtime source on each listing; on an M1 Air under load that was most of
// the server's thread for seconds at a time (Dec 4: "rotl2 ← round4 ← siphash ← fingerprint" in holds of 10 to 24 s).

const LOW = 0xffff_ffffn;

/** SipHash with `c` compression and `d` finalization rounds over `bytes`, keys k0 and k1. */
export function siphash(bytes: Uint8Array, k0 = 0n, k1 = 0n, c = 1, d = 3): bigint {
  const k0l = Number(k0 & LOW) >>> 0;
  const k0h = Number((k0 >> 32n) & LOW) >>> 0;
  const k1l = Number(k1 & LOW) >>> 0;
  const k1h = Number((k1 >> 32n) & LOW) >>> 0;
  let v0h = (k0h ^ 0x736f6d65) >>> 0;
  let v0l = (k0l ^ 0x70736575) >>> 0;
  let v1h = (k1h ^ 0x646f7261) >>> 0;
  let v1l = (k1l ^ 0x6e646f6d) >>> 0;
  let v2h = (k0h ^ 0x6c796765) >>> 0;
  let v2l = (k0l ^ 0x6e657261) >>> 0;
  let v3h = (k1h ^ 0x74656462) >>> 0;
  let v3l = (k1l ^ 0x79746573) >>> 0;
  let h = 0;
  let l = 0;
  const round = () => {
    // v0 += v1; v1 = rotl(v1, 13) ^ v0; v0 = rotl(v0, 32)
    l = (v0l + v1l) >>> 0;
    v0h = (v0h + v1h + (l < v0l ? 1 : 0)) >>> 0;
    v0l = l;
    h = ((v1h << 13) | (v1l >>> 19)) >>> 0;
    l = ((v1l << 13) | (v1h >>> 19)) >>> 0;
    v1h = (h ^ v0h) >>> 0;
    v1l = (l ^ v0l) >>> 0;
    h = v0h;
    v0h = v0l;
    v0l = h;
    // v2 += v3; v3 = rotl(v3, 16) ^ v2
    l = (v2l + v3l) >>> 0;
    v2h = (v2h + v3h + (l < v2l ? 1 : 0)) >>> 0;
    v2l = l;
    h = ((v3h << 16) | (v3l >>> 16)) >>> 0;
    l = ((v3l << 16) | (v3h >>> 16)) >>> 0;
    v3h = (h ^ v2h) >>> 0;
    v3l = (l ^ v2l) >>> 0;
    // v0 += v3; v3 = rotl(v3, 21) ^ v0
    l = (v0l + v3l) >>> 0;
    v0h = (v0h + v3h + (l < v0l ? 1 : 0)) >>> 0;
    v0l = l;
    h = ((v3h << 21) | (v3l >>> 11)) >>> 0;
    l = ((v3l << 21) | (v3h >>> 11)) >>> 0;
    v3h = (h ^ v0h) >>> 0;
    v3l = (l ^ v0l) >>> 0;
    // v2 += v1; v1 = rotl(v1, 17) ^ v2; v2 = rotl(v2, 32)
    l = (v2l + v1l) >>> 0;
    v2h = (v2h + v1h + (l < v2l ? 1 : 0)) >>> 0;
    v2l = l;
    h = ((v1h << 17) | (v1l >>> 15)) >>> 0;
    l = ((v1l << 17) | (v1h >>> 15)) >>> 0;
    v1h = (h ^ v2h) >>> 0;
    v1l = (l ^ v2l) >>> 0;
    h = v2h;
    v2h = v2l;
    v2l = h;
  };
  const length = bytes.length;
  const whole = length - (length % 8);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  for (let at = 0; at < whole; at += 8) {
    const ml = view.getUint32(at, true);
    const mh = view.getUint32(at + 4, true);
    v3l = (v3l ^ ml) >>> 0;
    v3h = (v3h ^ mh) >>> 0;
    for (let i = 0; i < c; i++) round();
    v0l = (v0l ^ ml) >>> 0;
    v0h = (v0h ^ mh) >>> 0;
  }
  let ll = 0;
  let lh = ((length & 0xff) << 24) >>> 0;
  for (let i = 0; i < length % 8; i++) {
    const byte = bytes[whole + i]!;
    if (i < 4) ll = (ll | (byte << (8 * i))) >>> 0;
    else lh = (lh | (byte << (8 * (i - 4)))) >>> 0;
  }
  v3l = (v3l ^ ll) >>> 0;
  v3h = (v3h ^ lh) >>> 0;
  for (let i = 0; i < c; i++) round();
  v0l = (v0l ^ ll) >>> 0;
  v0h = (v0h ^ lh) >>> 0;
  v2l = (v2l ^ 0xff) >>> 0;
  for (let i = 0; i < d; i++) round();
  const hi = (v0h ^ v1h ^ v2h ^ v3h) >>> 0;
  const lo = (v0l ^ v1l ^ v2l ^ v3l) >>> 0;
  return (BigInt(hi) << 32n) | BigInt(lo);
}

/** `fingerprint`: 12 hex digits naming what `parts` describe. */
export function fingerprint(parts: string[]): string {
  const chunks: Uint8Array[] = [];
  for (const part of parts) {
    chunks.push(new TextEncoder().encode(part), new Uint8Array([0xff]));
  }
  const bytes = Buffer.concat(chunks);
  const value = siphash(bytes) & 0xffff_ffff_ffffn;
  return value.toString(16).padStart(12, "0");
}
