// found_fit.ts: the finder's boxes cut to the words read inside them (Nov 29, At Work).

import { expect, test } from "bun:test";

import { fitMask, framesOf } from "../src/found_fit.ts";

test("a box is cut to the words read inside it, padded as a caption is, never past where it was", () => {
  // Two caption lines 60 px tall on a plate, under a box reaching far above them (the 1:02:40 caption).
  const lines = [
    { t: "as you know, we never arrest", b: [528, 909, 1396, 971] as [number, number, number, number] },
    { t: "somebody on one person's story.", b: [468, 976, 1446, 1041] as [number, number, number, number] },
    // The camera's stamp, outside the box: never its words.
    { t: "AXON BODY 4", b: [1200, 60, 1686, 104] as [number, number, number, number] },
  ];
  expect(fitMask([4961, 4967, 380, 754, 1599, 1080, "subtitle"], lines)).toEqual([4961, 4967, 448, 901, 1466, 1049, "subtitle"]);
  // Never wider than it was.
  expect(fitMask([0, 9, 500, 900, 1400, 1045, "subtitle"], lines)).toEqual([0, 9, 500, 901, 1400, 1045, "subtitle"]);
});

test("the picture's own lettering inside a box is left out, and a box nothing is read in stays as it was", () => {
  const caption = { t: "which is material harmful to a minor OK", b: [430, 968, 1496, 1016] as [number, number, number, number] };
  const car = { t: "BOU", b: [0, 943, 413, 1077] as [number, number, number, number] };
  expect(fitMask([1, 3, 0, 906, 1554, 1080, "subtitle"], [caption, car])).toEqual([1, 3, 415, 962, 1511, 1022, "subtitle"]);
  expect(fitMask([1, 3, 0, 906, 1554, 1080, "subtitle"], [])).toEqual([1, 3, 0, 906, 1554, 1080, "subtitle"]);
  expect(fitMask([1, 3, 0, 906, 1554, 1080, "subtitle"], [{ t: "--", b: [100, 950, 200, 990] }])).toEqual([1, 3, 0, 906, 1554, 1080, "subtitle"]);
});

test("a box is read at its middle frame, at three across one on a while, and where the finder looked for one there all through", () => {
  expect(framesOf([10, 12, 0, 0, 1, 1, "subtitle"], 1000, [[0, 30]], 30)).toEqual([11]);
  expect(framesOf([100, 700, 0, 0, 1, 1, "label"], 1000, [[0, 30]], 30)).toEqual([200, 400, 600]);
  expect(framesOf([-1, 10 ** 9, 0, 0, 1, 1, "label"], 900, [[0, 30]], 30)).toEqual([225, 450, 675]);
  // Never past the file's last frame.
  expect(framesOf([990, 1200, 0, 0, 1, 1, "label"], 1000, [[0, 40]], 30)).toEqual([995]);
});
