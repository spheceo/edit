// @vitest-environment happy-dom
// A thumbnail's footage at a lower quality, as Photoshop's JPEG quality.
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { saveAsJpeg } from "@edit/types/thumbnail_render";
import type { Thumbnail } from "@edit/types/thumbnails";
import { Quality } from "./page";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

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

it("lowers the footage and people cut out of it, never an overlay, a graphic or the words", () => {
  const image = (id: string, source: string) => ({ id, name: id, kind: "image", source, opacity: 100, x: 0, y: 0, width: 1280, height: 720, fit: "cover" });
  const layers = [image("base", "i1"), image("cut", "i2"), image("rec", "asset:bodycam-rec"), image("label", "i3"), { id: "words", name: "words", kind: "text", text: "hi" }];
  const thumb = { design: { layers }, images: [{ id: "i1", from: "openart" }, { id: "i2", from: "cutout" }, { id: "i3", from: "graphic" }] } as unknown as Thumbnail;
  const onChange = vi.fn();
  const node = document.createElement("div");
  const root = createRoot(node);
  act(() => root.render(<Quality thumb={thumb} onChange={onChange} />));
  const slider = node.querySelector("input")!;
  expect(slider.value).toBe("10");
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(slider, "3");
    slider.dispatchEvent(new Event("input", { bubbles: true }));
  });
  expect(onChange).toHaveBeenCalledWith(["base", "cut"], 3);
  act(() => root.render(<Quality thumb={{ ...thumb, design: { layers: [layers[2]] } } as Thumbnail} onChange={onChange} />));
  expect(node.textContent).toBe("");
  act(() => root.unmount());
});
