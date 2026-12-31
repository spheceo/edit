// What's where on a thumbnail, for moving things on it by hand (hands.tsx):
// each layer's box as it's seen, what a click lands on, what lines up with
// what, and a change to the layers as the server takes it.
//
// Only what can be seen can be clicked (Sphe, Dec 30: a REC overlay is a
// picture as big as the canvas, nearly all of it see-through, so a click goes
// through it to what's under). An overlay that does fill the canvas is passed
// over too, and picked up with a double click where nothing else is; the
// picture under everything, and an oval patch blended into it, never are.

import { drawLayer, fontOf, linesOf, shownText, textBounds, type Context, type Picture } from "@edit/types/thumbnail_render";
import { HEIGHT, WIDTH, type Design, type ImageLayer, type Layer, type TextLayer } from "@edit/types/thumbnails";

export type Point = { x: number; y: number };
type Edges = { l: number; r: number; t: number; b: number };

export const surface = (width: number, height: number) => {
  const made = document.createElement("canvas");
  made.width = width;
  made.height = height;
  return made;
};

let scratch: Context | null = null;
/** Somewhere to measure words. */
export const ruler = (): Context => (scratch ??= surface(8, 8).getContext("2d") as unknown as Context);

export const tidy = (n: number) => Math.round(n * 10) / 10;
export const turnOf = (layer: Layer) => layer.rotation ?? 0;
/** An angle the short way round: -180…180. */
export const short = (degrees: number) => ((((degrees + 180) % 360) + 360) % 360) - 180;

export function spin(at: Point, degrees: number, about: Point = { x: 0, y: 0 }): Point {
  const angle = (degrees * Math.PI) / 180;
  const [x, y] = [at.x - about.x, at.y - about.y];
  return { x: about.x + x * Math.cos(angle) - y * Math.sin(angle), y: about.y + x * Math.sin(angle) + y * Math.cos(angle) };
}

// ---------------------------------------------------------------- what a picture shows of itself

/** Alpha past which a pixel is there to be seen (and clicked): softer than this is glow and shadow. */
const SEEN = 60;
/** A quarter of the canvas each way is fine enough to click on. */
const CELL = 4;
const COLS = WIDTH / CELL;
const ROWS = HEIGHT / CELL;

type Seen = { cells: Uint8Array; share: number };
const seen = new Map<string, Seen>();
const insets = new Map<Picture, Edges>();

function pixelsOf(canvas: HTMLCanvasElement): Uint8ClampedArray {
  return canvas.getContext("2d")!.getImageData(0, 0, canvas.width, canvas.height).data;
}

/** The part of a picture that isn't see-through, as shares of it. */
function insetOf(picture: Picture): Edges {
  const kept = insets.get(picture);
  if (kept !== undefined) return kept;
  const [w, h] = [320, Math.max(1, Math.round((320 * picture.height) / picture.width))];
  const small = surface(w, h);
  small.getContext("2d")!.drawImage(picture as HTMLImageElement, 0, 0, w, h);
  const data = pixelsOf(small);
  let [l, t, r, b] = [w, h, 0, 0];
  for (let y = 0; y < h; y++)
    for (let x = 0; x < w; x++)
      if (data[(y * w + x) * 4 + 3]! > SEEN) {
        l = Math.min(l, x);
        r = Math.max(r, x + 1);
        t = Math.min(t, y);
        b = Math.max(b, y + 1);
      }
  const inset = r > l ? { l: l / w, t: t / h, r: r / w, b: b / h } : { l: 0, t: 0, r: 1, b: 1 };
  insets.set(picture, inset);
  return inset;
}

export type Pictures = (source: string) => Picture | null;

/** Where a picture layer has something to see, over the canvas; null while its picture isn't in. */
function seenOf(layer: ImageLayer, picture: Pictures): Seen | null {
  if (picture(layer.source) === null) return null;
  const { source, x, y, width, height, fit, zoom, focusX, focusY, flip, rotation } = layer;
  const key = JSON.stringify([source, x, y, width, height, fit, zoom, focusX, focusY, flip, rotation]);
  const kept = seen.get(key);
  if (kept !== undefined) return kept;
  const small = surface(COLS, ROWS);
  const bare: ImageLayer = { ...layer, x: x / CELL, y: y / CELL, width: width / CELL, height: height / CELL, opacity: 100, shadow: undefined, adjust: undefined, quality: undefined, mask: undefined };
  drawLayer(small.getContext("2d") as unknown as Context, bare, { picture, canvas: surface }, COLS, ROWS);
  const data = pixelsOf(small);
  const cells = new Uint8Array(COLS * ROWS);
  let count = 0;
  for (let i = 0; i < cells.length; i++)
    if (data[i * 4 + 3]! > SEEN) {
      cells[i] = 1;
      count++;
    }
  const made = { cells, share: count / cells.length };
  seen.set(key, made);
  if (seen.size > 64) seen.delete(seen.keys().next().value!);
  return made;
}

// ---------------------------------------------------------------- where things are

export type Box = { x: number; y: number; w: number; h: number; pivot: Point; turn: number };

/** A layer's box as it's seen, before it's turned, and the point it turns about. */
export function boxOf(layer: Layer, picture: Pictures): Box {
  if (layer.kind === "text") {
    const found = textBounds(ruler(), layer);
    const [padX, padY] = [layer.box?.padX ?? 0, layer.box?.padY ?? 0];
    return { x: found.x - padX, y: found.y - padY, w: found.width + padX * 2, h: found.height + padY * 2, pivot: { x: layer.x, y: layer.y }, turn: turnOf(layer) };
  }
  const shown = picture(layer.source);
  // Only a stretched picture's own edges are its box's: another fit crops it or leaves room round it.
  const inset = shown === null || layer.fit !== "stretch" ? { l: 0, t: 0, r: 1, b: 1 } : insetOf(shown);
  const [l, r] = layer.flip ? [1 - inset.r, 1 - inset.l] : [inset.l, inset.r];
  return {
    x: layer.x + l * layer.width,
    y: layer.y + inset.t * layer.height,
    w: (r - l) * layer.width,
    h: (inset.b - inset.t) * layer.height,
    pivot: { x: layer.x + layer.width / 2, y: layer.y + layer.height / 2 },
    turn: turnOf(layer),
  };
}

const corners = ({ l, t, r, b }: Edges): Point[] => [{ x: l, y: t }, { x: r, y: t }, { x: r, y: b }, { x: l, y: b }];

export function cornersOf(layer: Layer, picture: Pictures): Point[] {
  const box = boxOf(layer, picture);
  return corners({ l: box.x, t: box.y, r: box.x + box.w, b: box.y + box.h }).map((one) => spin(one, box.turn, box.pivot));
}

/** The edges of some corners, measured along a tilt (0: the canvas's own). */
export function edgesOf(points: Point[], turn = 0): Edges {
  const at = points.map((one) => spin(one, -turn));
  const [xs, ys] = [at.map((one) => one.x), at.map((one) => one.y)];
  return { l: Math.min(...xs), r: Math.max(...xs), t: Math.min(...ys), b: Math.max(...ys) };
}

const sharedTurn = (layers: Layer[]) => (new Set(layers.map(turnOf)).size === 1 ? turnOf(layers[0]!) : 0);

/** The one box round some layers, at their tilt when they share one: its corners size and turn them together. */
export function frameOf(layers: Layer[], picture: Pictures): Point[] {
  if (layers.length === 1) return cornersOf(layers[0]!, picture);
  const turn = sharedTurn(layers);
  const box = edgesOf(layers.flatMap((one) => cornersOf(one, picture)), turn);
  const pad = 6;
  return corners({ l: box.l - pad, t: box.t - pad, r: box.r + pad, b: box.b + pad }).map((one) => spin(one, turn));
}

/** The side of a caption that stays put as its words change (0 left, 1 right): the one nearer the canvas's edge, else its middle. */
export function heldSide(layer: TextLayer, picture: Pictures): number {
  const box = edgesOf(cornersOf(layer, picture));
  const middle = (box.l + box.r) / 2;
  return middle < WIDTH * 0.4 ? 0 : middle > WIDTH * 0.6 ? 1 : 0.5;
}

export function sideOf(layer: Layer, held: number, picture: Pictures): Point {
  const [a, b, c, d] = cornersOf(layer, picture) as [Point, Point, Point, Point];
  const [left, right] = [{ x: (a.x + d.x) / 2, y: (a.y + d.y) / 2 }, { x: (b.x + c.x) / 2, y: (b.y + c.y) / 2 }];
  return { x: left.x + (right.x - left.x) * held, y: left.y + (right.y - left.y) * held };
}

/** A caption with other words: they grow away from the canvas's edge, and stay on one line where they were on one. */
export function reworded(layer: TextLayer, text: string, oneLine: boolean, picture: Pictures): TextLayer {
  const held = heldSide(layer, picture);
  const from = sideOf(layer, held, picture);
  const next = { ...layer, text };
  if (oneLine) {
    const context = ruler();
    context.font = fontOf(next);
    const widest = Math.max(...shownText(next).split("\n").map((line) => context.measureText(line).width));
    if (widest > next.width) next.width = Math.ceil(widest) + 4;
  }
  const to = sideOf(next, held, picture);
  return { ...next, x: tidy(next.x + from.x - to.x), y: tidy(next.y + from.y - to.y) };
}

/** Whether each of a caption's lines is one it was written with, none wrapped. */
export const unwrapped = (layer: TextLayer): boolean => linesOf(ruler(), layer).length === layer.text.split("\n").length;

/** Where in a caption's words a point falls, as an index into its text. */
export function letterAt(layer: TextLayer, at: Point): number {
  const context = ruler();
  const { x, y, width, lines } = textBounds(context, layer);
  const point = spin(at, -turnOf(layer), { x: layer.x, y: layer.y });
  const row = Math.min(lines.length - 1, Math.max(0, Math.round((point.y - y - layer.size / 2) / (layer.size * layer.lineHeight))));
  // The words as drawn, matched back to the words as typed (a run of spaces is drawn as one, a wrap drops its own).
  const next = (from: number) => {
    let i = from;
    while (i < layer.text.length && /\s/.test(layer.text[i]!)) i++;
    return i;
  };
  let typed = 0;
  let stops: number[] = [];
  for (const line of lines.slice(0, row + 1)) {
    stops = [];
    for (const word of line.split(" ").filter(Boolean)) {
      if (stops.length > 0) stops.push(typed);
      typed = next(typed);
      for (let i = 0; i < word.length; i++) stops.push(typed++);
    }
    // An empty line of its own.
    if (stops.length === 0 && layer.text[typed] === "\n") typed++;
    stops.push(typed);
  }
  const line = lines[row]!;
  const wide = context.measureText(line).width;
  const left = layer.align === "left" ? x : layer.align === "right" ? x + width - wide : x + (width - wide) / 2;
  let best = 0;
  let nearest = Infinity;
  for (let i = 0; i <= line.length; i++) {
    const away = Math.abs(left + context.measureText(line.slice(0, i)).width - point.x);
    if (away < nearest) [nearest, best] = [away, i];
  }
  return Math.min(layer.text.length, stops[best] ?? typed);
}

// ---------------------------------------------------------------- what a click lands on

/** A picture seen over this much of the canvas fills it: a click goes past it. */
const FILLS = 0.4;
/** Past this much it gives way to anything smaller under it. */
const LARGE = 0.15;

const visible = (layer: Layer) => !layer.hidden && layer.opacity > 0 && !(layer.kind === "image" && layer.mask !== undefined);
const shareOf = (layer: Layer, picture: Pictures) => (layer.kind === "text" ? 0 : (seenOf(layer, picture)?.share ?? 0));
export const fills = (layer: Layer, picture: Pictures): boolean => shareOf(layer, picture) > FILLS;

/** The overlays that fill the canvas, top first: a double click's. Never the lowest, which is the picture itself. */
export const filling = (design: Design, picture: Pictures): Layer[] => design.layers.filter((layer) => visible(layer) && fills(layer, picture)).slice(1).reverse();

/** What's under a point, within `reach` canvas px of it: right on a thing before beside one, the small before the large, then the top one. */
export function layerAt(design: Design, at: Point, reach: number, picture: Pictures): Layer | null {
  const under: { layer: Layer; order: number; on: number; size: number }[] = [];
  design.layers.forEach((layer, order) => {
    if (!visible(layer)) return;
    let away = Infinity;
    let share = 0;
    if (layer.kind === "text") {
      // All of its box: the gaps between letters are the caption too.
      const box = boxOf(layer, picture);
      const point = spin(at, -box.turn, box.pivot);
      away = Math.hypot(Math.max(box.x - point.x, 0, point.x - box.x - box.w), Math.max(box.y - point.y, 0, point.y - box.y - box.h));
    } else {
      const found = seenOf(layer, picture);
      if (found === null || found.share > FILLS) return;
      share = found.share;
      const [cx, cy, r] = [Math.floor(at.x / CELL), Math.floor(at.y / CELL), Math.ceil(reach / CELL)];
      for (let j = -r; j <= r; j++)
        for (let i = -r; i <= r; i++) {
          const [px, py] = [cx + i, cy + j];
          if (px >= 0 && py >= 0 && px < COLS && py < ROWS && found.cells[py * COLS + px] === 1) away = Math.min(away, Math.hypot(i, j) * CELL);
        }
    }
    if (away <= reach) under.push({ layer, order, on: away <= CELL ? 0 : 1, size: share < LARGE ? 0 : share });
  });
  under.sort((a, b) => a.on - b.on || a.size - b.size || b.order - a.order);
  return under[0]?.layer ?? null;
}

/** What a box dragged over the canvas takes in: whatever is mostly inside it. */
export function layersIn(design: Design, band: Edges, picture: Pictures): string[] {
  return design.layers
    .filter((layer) => {
      if (!visible(layer) || fills(layer, picture)) return false;
      const box = edgesOf(cornersOf(layer, picture));
      const inside = Math.max(0, Math.min(box.r, band.r) - Math.max(box.l, band.l)) * Math.max(0, Math.min(box.b, band.b) - Math.max(box.t, band.t));
      return inside > (box.r - box.l) * (box.b - box.t) * 0.6;
    })
    .map((layer) => layer.id);
}

// ---------------------------------------------------------------- lining up

export type Guide = [Point, Point];

/**
 * A move nudged so edges and middles meet: with the things at the same tilt
 * beside it, else with the canvas's middle. `movers` are where they started.
 */
export function linedUp(design: Design, movers: Layer[], by: Point, reach: number, picture: Pictures): { by: Point; guides: Guide[] } {
  const ids = new Set(movers.map((one) => one.id));
  const all = movers.flatMap((one) => cornersOf(one, picture));
  const turn = sharedTurn(movers);
  const moved = spin(by, -turn);
  const mine = edgesOf(all, turn);
  const me = { l: mine.l + moved.x, r: mine.r + moved.x, t: mine.t + moved.y, b: mine.b + moved.y };
  type Meet = { by: number; at: number; it: Edges } | null;
  const nearer = (best: Meet, pairs: [number, number][], it: Edges): Meet => pairs.reduce((now, [a, b]) => (Math.abs(b - a) < Math.min(reach, Math.abs(now?.by ?? Infinity)) ? { by: b - a, at: b, it } : now), best);
  let x: Meet = null;
  let y: Meet = null;
  for (const other of design.layers) {
    if (ids.has(other.id) || turnOf(other) !== turn || !visible(other) || fills(other, picture)) continue;
    const it = edgesOf(cornersOf(other, picture), turn);
    x = nearer(x, [[me.l, it.l], [me.r, it.r], [(me.l + me.r) / 2, (it.l + it.r) / 2], [me.l, it.r], [me.r, it.l]], it);
    y = nearer(y, [[me.t, it.t], [me.b, it.b], [(me.t + me.b) / 2, (it.t + it.b) / 2]], it);
  }
  if (movers.length === 1 && turn === 0 && fills(movers[0]!, picture)) {
    const canvas = { l: 0, r: WIDTH, t: 0, b: HEIGHT };
    x = nearer(x, [[me.l, 0], [me.r, WIDTH]], canvas);
    y = nearer(y, [[me.t, 0], [me.b, HEIGHT]], canvas);
  }
  const nudge = spin({ x: x?.by ?? 0, y: y?.by ?? 0 }, turn);
  const past = 14;
  const guides: Guide[] = [];
  if (x !== null) guides.push([spin({ x: x.at, y: Math.min(me.t, x.it.t) - past }, turn), spin({ x: x.at, y: Math.max(me.b, x.it.b) + past }, turn)]);
  if (y !== null) guides.push([spin({ x: Math.min(me.l, y.it.l) - past, y: y.at }, turn), spin({ x: Math.max(me.r, y.it.r) + past, y: y.at }, turn)]);
  if (x === null && y === null) {
    const flat = edgesOf(all);
    const [mx, my] = [WIDTH / 2 - (flat.l + flat.r) / 2 - by.x, HEIGHT / 2 - (flat.t + flat.b) / 2 - by.y];
    if (Math.abs(mx) < reach) {
      nudge.x = mx;
      guides.push([{ x: WIDTH / 2, y: 0 }, { x: WIDTH / 2, y: HEIGHT }]);
    }
    if (Math.abs(my) < reach) {
      nudge.y = my;
      guides.push([{ x: 0, y: HEIGHT / 2 }, { x: WIDTH, y: HEIGHT / 2 }]);
    }
  }
  return { by: { x: by.x + nudge.x, y: by.y + nudge.y }, guides };
}

// ---------------------------------------------------------------- where each sits, for Claude

const nameOf = (layer: Layer) => (layer.kind === "text" ? `“${shownText(layer)}”` : layer.name);

/**
 * Where each thing sits against what's beside it, in words ("left edge in line
 * with “BEFORE”, 12 px above “BEFORE”"): what a rule for the next thumbnail is
 * made of. Said here because only the page measures a caption as it's drawn.
 */
export function placesOf(design: Design, picture: Pictures): Record<string, string> {
  // An overlay's frame is round everything: nothing sits beside it.
  const things = design.layers.filter((layer) => visible(layer) && !(layer.kind === "image" && layer.width * layer.height > WIDTH * HEIGHT * 0.3));
  const out: Record<string, string> = {};
  for (const layer of things) {
    const said: string[] = [];
    for (const other of things) {
      if (other === layer) continue;
      const level = turnOf(layer) === turnOf(other);
      const turn = level && layer.kind === "text" && other.kind === "text" ? turnOf(layer) : 0;
      const [a, b] = [edgesOf(cornersOf(layer, picture), turn), edgesOf(cornersOf(other, picture), turn)];
      if (level) {
        if (Math.abs(a.l - b.l) <= 4) said.push(`left edge in line with ${nameOf(other)}`);
        else if (Math.abs(a.r - b.r) <= 4) said.push(`right edge in line with ${nameOf(other)}`);
        else if (Math.abs((a.l + a.r) / 2 - (b.l + b.r) / 2) <= 4) said.push(`centred on ${nameOf(other)}`);
      }
      const [across, down] = [Math.min(a.r, b.r) - Math.max(a.l, b.l), Math.min(a.b, b.b) - Math.max(a.t, b.t)];
      if (across > 0 && down <= 0 && down > -120) said.push(`${Math.round(-down)} px ${a.t < b.t ? "above" : "below"} ${nameOf(other)}`);
      else if (down > 0 && across <= 0 && across > -120) said.push(`${Math.round(-across)} px ${a.l < b.l ? "left" : "right"} of ${nameOf(other)}`);
    }
    if (said.length > 0) out[layer.id] = said.join(", ");
  }
  return out;
}

// ---------------------------------------------------------------- a change to the layers

/** What a hand changes of a layer. */
export type Patch = { text?: string; name?: string; x?: number; y?: number; width?: number; height?: number; size?: number; rotation?: number };

/** A change as the server takes it (thumbnails/by_hand.rs). */
export type LayersChange = {
  changes?: ({ id: string } & Patch)[];
  remove?: string[];
  /** Put back after being taken off: `shadow: null` says it has none, where leaving it out means the house's. */
  add?: (Omit<Layer, "shadow"> & { shadow?: Layer["shadow"] | null })[];
  /** Every layer's id, bottom first. */
  order?: string[];
  places?: Record<string, string>;
};

export function patched(layer: Layer, patch: Patch | undefined): Layer {
  if (patch === undefined) return layer;
  const next = { ...layer, ...patch } as Layer;
  if (!next.rotation) delete next.rotation;
  return next;
}

/** The layout with a change made, as the server will answer it. */
export function withChange(design: Design, change: LayersChange): Design {
  const by = new Map((change.changes ?? []).map(({ id, ...patch }) => [id, patch]));
  let layers = design.layers.filter((one) => !change.remove?.includes(one.id)).map((one) => patched(one, by.get(one.id)));
  for (const { shadow, ...layer } of change.add ?? []) layers.push({ ...layer, ...(shadow ? { shadow } : {}) } as Layer);
  if (change.order !== undefined) {
    const at = new Map(change.order.map((id, index) => [id, index]));
    layers = [...layers].sort((a, b) => (at.get(a.id) ?? 0) - (at.get(b.id) ?? 0));
  }
  return { ...design, layers };
}
