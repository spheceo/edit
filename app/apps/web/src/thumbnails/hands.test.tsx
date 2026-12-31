// @vitest-environment happy-dom
// Moving, sizing and retyping things on the thumbnail itself.
import { act, createRef, useReducer } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Design, Layer } from "../lib/thumbnails";
import { Hands } from "./hands";
import { layerAt, letterAt, linedUp, placesOf, reworded, unwrapped, withChange, type LayersChange, type Pictures } from "./layers";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** A canvas whose letters are all half as wide as they're tall, and whose pictures are solid. */
function context() {
  const own = {
    font: "",
    measureText(text: string) {
      return { width: (text.length * Number(/([\d.]+)px/.exec(own.font)?.[1] ?? 10)) / 2, fontBoundingBoxAscent: 8, fontBoundingBoxDescent: 2, actualBoundingBoxAscent: 8, actualBoundingBoxDescent: 2 };
    },
    getImageData: (_x: number, _y: number, width: number, height: number) => ({ data: new Uint8ClampedArray(width * height * 4).fill(255), width, height }),
    createImageData: (width: number, height: number) => ({ data: new Uint8ClampedArray(width * height * 4), width, height }),
  } as { font: string; measureText: (text: string) => object } & Record<string, unknown>;
  return new Proxy(own, { get: (on, key) => (key in on ? on[key as string] : () => {}), set: (on, key, value) => ((on[key as string] = value), true) });
}

const caption = (id: string, text: string, x: number, y: number, more: object = {}) =>
  ({ id, name: text, kind: "text", text, x, y, width: 400, size: 60, font: "Montserrat", weight: 800, italic: false, casing: "keep", align: "center", lineHeight: 1, letterSpacing: 0, color: "#fff", opacity: 100, ...more }) as unknown as Layer & { kind: "text" };
const full = (id: string) => ({ id, name: id, kind: "image", source: id, x: 0, y: 0, width: 1280, height: 720, fit: "stretch", zoom: 1, focusX: 50, focusY: 50, opacity: 50 }) as unknown as Layer;
const picture = ((source: string) => ({ width: 1280, height: 720, source })) as unknown as Pictures;

let node: HTMLElement;
let root: Root;
let design: Design;
let sent: LayersChange[];
let clock = 0;

const show = () => act(() => root.render(<Page />));
const canvas = createRef<HTMLCanvasElement>();
function Page() {
  const [, render] = useReducer((n: number) => n + 1, 0);
  return (
    <div>
      <canvas ref={canvas} />
      <Hands
        canvas={canvas}
        design={design}
        picture={picture as never}
        tick={0}
        scale={1}
        disabled={false}
        onChange={(change) => {
          sent.push(change);
          design = withChange(design, change);
          render();
        }}
      />
    </div>
  );
}

beforeEach(() => {
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(context as never);
  vi.spyOn(HTMLCanvasElement.prototype, "getBoundingClientRect").mockReturnValue({ left: 0, top: 0, width: 1280, height: 720 } as DOMRect);
  vi.stubGlobal("requestAnimationFrame", (run: () => void) => (run(), 0));
  HTMLElement.prototype.setPointerCapture = () => {};
  design = { layers: [full("base"), caption("top", "moments", 300, 100), caption("big", "BEFORE", 300, 300)] };
  sent = [];
  clock = 0;
  node = document.createElement("div");
  document.body.append(node);
  root = createRoot(node);
  show();
});
afterEach(() => {
  act(() => root.unmount());
  node.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const at = (type: string, x: number, y: number, more: PointerEventInit = {}) => {
  const event = new PointerEvent(type, { bubbles: true, cancelable: true, button: 0, clientX: x, clientY: y, pointerId: 1, ...more });
  Object.defineProperty(event, "timeStamp", { value: clock });
  act(() => void node.querySelector("[data-hands]")!.dispatchEvent(event));
};
/** A click, a second after the last thing done. */
const click = (x: number, y: number, more: PointerEventInit = {}, after = 1_000) => {
  clock += after;
  at("pointerdown", x, y, more);
  at("pointerup", x, y, more);
};
const drag = (x: number, y: number, toX: number, toY: number, more: PointerEventInit = {}) => {
  clock += 1_000;
  at("pointerdown", x, y, more);
  at("pointermove", (x + toX) / 2, (y + toY) / 2, more);
  at("pointermove", toX, toY, more);
  at("pointerup", toX, toY, more);
};
const key = (name: string, more: KeyboardEventInit = {}) => act(() => void window.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true, ...more })));
const field = () => node.querySelector("textarea");
const range = () => [field()!.selectionStart, field()!.selectionEnd];
const layer = (id: string) => design.layers.find((one) => one.id === id)! as Layer & { kind: "text" };

it("takes all a caption's words on the first click, and puts the cursor where the second lands", () => {
  click(300, 300);
  expect(range()).toEqual([0, 6]);
  // Six letters 30 px wide round 300: the third ends at 300, the fifth at 360.
  click(300, 300);
  expect(range()).toEqual([3, 3]);
  click(361, 300);
  expect(range()).toEqual([5, 5]);
  // Again at once: the word.
  click(361, 300, {}, 100);
  expect(range()).toEqual([0, 6]);
  expect(sent).toEqual([]);
});

it("never opens a caption's words on a Shift-click, and closes them when another is added", () => {
  click(300, 300, { shiftKey: true });
  click(300, 100, { shiftKey: true });
  expect(field()).toBeNull();
  drag(300, 300, 340, 420);
  expect(sent.at(-1)!.changes).toEqual([
    { id: "big", x: 340, y: 420 },
    { id: "top", x: 340, y: 220 },
  ]);
  key("Escape");
  click(340, 420);
  expect(field()).not.toBeNull();
  click(340, 220, { shiftKey: true });
  expect(field()).toBeNull();
  expect(sent).toHaveLength(1);
});

it("moves a caption that's dragged while its words are open, keeping what was typed", () => {
  click(300, 300);
  act(() => {
    field()!.value = "AFTER";
    field()!.dispatchEvent(new Event("input", { bubbles: true }));
  });
  drag(290, 300, 290, 450);
  expect(field()).toBeNull();
  expect(layer("big").text).toBe("AFTER");
  expect(layer("big").name).toBe("AFTER");
  expect(layer("big").y).toBe(450);
});

it("takes changes back and makes them again, over what Claude did since", () => {
  drag(300, 300, 300, 500);
  design = withChange(design, { changes: [{ id: "big", text: "CLAUDE'S" }] });
  show();
  key("z", { ctrlKey: true });
  expect([layer("big").y, layer("big").text]).toEqual([300, "CLAUDE'S"]);
  key("z", { ctrlKey: true, shiftKey: true });
  expect(layer("big").y).toBe(500);
  key("Delete");
  expect(design.layers.map((one) => one.id)).toEqual(["base", "top"]);
  key("z", { ctrlKey: true });
  expect(design.layers.map((one) => one.id)).toEqual(["base", "top", "big"]);
});

it("sends a run of nudges as one change, even when the page is left at once", () => {
  click(300, 300, { shiftKey: true });
  for (let i = 0; i < 3; i++) key("ArrowRight");
  key("ArrowDown", { shiftKey: true });
  expect(sent).toEqual([]);
  act(() => root.unmount());
  expect(sent.map((one) => one.changes)).toEqual([[{ id: "big", x: 303, y: 310 }]]);
  root = createRoot(node);
});

it("sizes several from a corner, the room between them with them", () => {
  click(300, 300, { shiftKey: true });
  click(300, 100, { shiftKey: true });
  const corner = [...node.querySelectorAll("circle")].map((one) => [Number(one.getAttribute("cx")), Number(one.getAttribute("cy"))])[2]!;
  const [left, top] = [...node.querySelectorAll("circle")].map((one) => [Number(one.getAttribute("cx")), Number(one.getAttribute("cy"))])[0]!;
  drag(corner[0]!, corner[1]!, corner[0]! + (corner[0]! - left!) / 2, corner[1]! + (corner[1]! - top!) / 2);
  expect([layer("top").size, layer("big").size]).toEqual([90, 90]);
  expect(layer("big").y - layer("top").y).toBeCloseTo(300, 0);
});

it("goes past a full-screen overlay until it's picked up with a double click", () => {
  design = { layers: [...design.layers, full("tint")] };
  show();
  drag(700, 600, 760, 640);
  expect(sent).toEqual([]);
  drag(300, 300, 300, 420);
  expect(sent.at(-1)!.changes).toEqual([{ id: "big", y: 420 }]);
  key("Escape");
  click(700, 600);
  click(700, 600, {}, 100);
  at("dblclick", 700, 600);
  drag(700, 600, 800, 650);
  expect(sent.at(-1)!.changes).toEqual([{ id: "tint", x: 100, y: 50 }]);
  // The picture itself, never.
  expect(layer("base").x).toBe(0);
});

it("finds what's under a point, and the letter", () => {
  const turned = caption("t", "one two", 640, 360, { rotation: 90 });
  expect(layerAt({ layers: [turned] }, { x: 640, y: 440 }, 4, picture)?.id).toBe("t");
  expect(layerAt({ layers: [turned] }, { x: 740, y: 360 }, 4, picture)).toBeNull();
  // Turned a quarter, its words run down the canvas.
  expect(letterAt(turned, { x: 640, y: 360 - 105 })).toBe(0);
  expect(letterAt(turned, { x: 640, y: 360 + 105 })).toBe(7);
  // Two lines, and spaces the drawing drops.
  const lines = caption("l", "one\n  two", 640, 360);
  expect(letterAt(lines, { x: 0, y: 400 })).toBe(6);
  expect(letterAt(lines, { x: 1280, y: 300 })).toBe(3);
});

it("lines a caption's edge up with another's, and says where it sits", () => {
  const [one, other] = [caption("a", "wide words", 400, 300), caption("b", "short", 330, 200)];
  const { by, guides } = linedUp({ layers: [one, other] }, [other], { x: -3, y: 0 }, 6, picture);
  expect(330 + by.x - 75).toBe(400 - 150);
  expect(guides).toHaveLength(1);
  const places = placesOf({ layers: [one, { ...other, x: 325 }] }, picture);
  expect(places["b"]).toContain("left edge in line with “wide words”");
});

it("grows a caption by the edge away from it, on one line where it was on one", () => {
  const near = caption("a", "WAS", 100, 300, { width: 120 });
  const longer = reworded(near, "IS NOW LONGER", unwrapped(near), picture);
  expect(unwrapped(longer)).toBe(true);
  // Its left edge stays where it was.
  expect(longer.x - (13 * 30) / 2).toBeCloseTo(100 - (3 * 30) / 2, 0);
});
