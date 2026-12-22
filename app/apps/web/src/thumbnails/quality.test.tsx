// A thumbnail's footage at a lower quality, as Photoshop's JPEG quality (the agent's `quality` on a picture's layer).
import { expect, it } from "vitest";

import { saveAsJpeg } from "@edit/types/thumbnail_render";

/** A soft slope of grey with fine texture, 40×24, see-through left of `clear`. */
function picture(clear = 0) {
  const [width, height] = [40, 24];
  const data = new Uint8ClampedArray(width * height * 4);
  for (let y = 0; y < height; y++)
    for (let x = clear; x < width; x++) data.set([90 + x * 2 + ((x * 7 + y * 13) % 11), 80 + x * 2, 70 + x * 2, 255], (y * width + x) * 4);
  return { data, width, height };
}

/** How far the picture is from what it was, on average. */
const lost = (coarser: number) => {
  const [was, now] = [picture(), picture()];
  saveAsJpeg(now, coarser);
  return now.data.reduce((sum, value, at) => sum + Math.abs(value - was.data[at]!), 0) / now.data.length;
};

it("loses more the coarser it's saved, without the whole picture's light shifting", () => {
  expect(lost(1.5)).toBeGreaterThan(0.5);
  expect(lost(5)).toBeGreaterThan(lost(1.5));
  const now = picture();
  saveAsJpeg(now, 5);
  const mean = (data: Uint8ClampedArray) => data.reduce((sum, value) => sum + value, 0) / data.length;
  expect(Math.abs(mean(now.data) - mean(picture().data))).toBeLessThan(6);
});

it("leaves a cutout's see-through parts alone, and no dark edge beside them", () => {
  const now = picture(20);
  saveAsJpeg(now, 5);
  for (let y = 0; y < now.height; y++) {
    expect(now.data[(y * now.width + 19) * 4 + 3]).toBe(0);
    expect(now.data[(y * now.width + 20) * 4]).toBeGreaterThan(95);
  }
});
