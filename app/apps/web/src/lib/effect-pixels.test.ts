// Exercise the exact page helper used by the signed-out render workbench.
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { expect, test } from "vitest";

const source = readFileSync(
  new URL("../../../../crates/edit-server/src/effects/effect_pixels.html", import.meta.url),
  "utf8",
);
const code = source.slice(source.indexOf("  const littleEndian"), source.indexOf("  let sending"));
const pack: (pixels: Uint8Array, width: number, height: number) => Uint32Array | null = runInNewContext(
  code + "\npackRows;",
);

test("flat margins and literal bytes survive a second send into the same scratch space", async () => {
  const w = 320, h = 240;
  const first = new Uint32Array(w * h).fill(0x29030715);
  first.fill(0, w, 2 * w);
  first[2 * w + 3] = 0x74980010;
  first[2 * w + 5] = 0x54000000;
  first[4 * w - 1] = 0xffffffff;
  const words = pack(new Uint8Array(first.buffer), w, h)!;
  expect(words.length).toBe(1 + 2 * h + 4);
  const message = new Blob([new Uint8Array(words.buffer as ArrayBuffer, 0, words.byteLength)]);
  pack(new Uint8Array(first.byteLength), w, h);
  const before = new Uint32Array(await message.arrayBuffer());
  expect(Array.from(before.slice(0, 13))).toEqual([
    0x31524745,
    0x29030715, w,
    0, w,
    0x29030715, (3 << 16) | 3, 0x74980010, 0x29030715, 0x54000000,
    0x29030715, (1 << 16) | (w - 1), 0xffffffff,
  ]);
});

test("small, unaligned and detailed pictures retain the raw path", () => {
  const w = 320, h = 240;
  expect(pack(new Uint8Array(40000), 100, 100)).toBeNull();
  expect(pack(new Uint8Array(4 * w * h + 1).subarray(1), w, h)).toBeNull();
  const textured = new Uint32Array(w * h);
  for (let i = 0; i < textured.length; ++i) textured[i] = i;
  const pixels = new Uint8Array(textured.buffer);
  expect(pack(pixels, w, h)).toBeNull();
  // Passing the cheap sample still cannot exceed the size cap.
  for (let row = 0; row < h; ++row) textured[row * w + w - 1] = row * w;
  expect(pack(pixels, w, h)).toBeNull();
});
