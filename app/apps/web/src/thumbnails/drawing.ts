// A thumbnail's layout drawn on the page, by the drawing Claude's looks use
// (@edit/types/thumbnail_render): its faces and pictures loaded once, and each
// layer's drawing kept, so changing one draws only that one again.

import { useCallback, useEffect, useState } from "react";

import { drawLayer, type Context as DrawContext } from "@edit/types/thumbnail_render";
import { HEIGHT, WIDTH } from "@edit/types/thumbnails";

import { machinePath } from "../lib/devices";
import { sourceUrl, type Design, type Layer } from "../lib/thumbnails";
import { cornersOf, edgesOf, surface } from "./layers";

// The caption faces ship with Edit (the server has them); Helvetica Neue, Arial Black and Impact are the Mac's own.
let fontsAdded = false;
export function addFonts(): void {
  if (fontsAdded) return;
  fontsAdded = true;
  for (const [family, file] of [
    ["Montserrat", "Montserrat.ttf"],
    ["Arabic-font-2013", "Arabic-font-2013.ttf"],
    ["ITC Avant Garde Gothic", "ITCAvantGardeGothic-Bold.otf"],
  ] as const) {
    const face = new FontFace(family, `url("${machinePath("/api/thumbnails/fonts/" + encodeURIComponent(file))}")`, { weight: "100 900" });
    void face.load().then((loaded) => document.fonts.add(loaded), () => {});
  }
}

// ---------------------------------------------------------------- pictures, as the canvas loads them

const loaded = new Map<string, HTMLImageElement | null>();
/** Every picture the given layouts show (the one showing and each version's), loaded once; the tick moves as they land. */
export function usePictures(id: string, designs: Design[]): [(source: string) => HTMLImageElement | null, number] {
  const [tick, setTick] = useState(0);
  const sources = [...new Set(designs.flatMap((design) => design.layers.flatMap((layer) => (layer.kind === "image" ? [layer.source] : []))))].join("\n");
  useEffect(() => {
    for (const source of sources === "" ? [] : sources.split("\n")) {
      const url = sourceUrl(id, source);
      if (loaded.has(url)) continue;
      loaded.set(url, null);
      const image = new Image();
      image.onload = () => {
        loaded.set(url, image);
        setTick((n) => n + 1);
      };
      // Tried again with the next change, not never.
      image.onerror = () => loaded.delete(url);
      image.src = url;
    }
  }, [id, sources]);
  // A caption's face landing redraws too (what was drawn in a stand-in face isn't kept).
  useEffect(() => {
    const landed = () => {
      faces++;
      setTick((n) => n + 1);
    };
    document.fonts.addEventListener("loadingdone", landed);
    return () => document.fonts.removeEventListener("loadingdone", landed);
  }, []);
  const picture = useCallback((source: string) => loaded.get(sourceUrl(id, source)) ?? null, [id]);
  return [picture, tick];
}

/** How many caption faces have landed: a drawing made before one did isn't the same drawing. */
let faces = 0;

const layerDrawings = new Map<string, HTMLCanvasElement>();
/** One layer drawn as it stands on the canvas, on nothing. */
export function layerDrawing(layer: Layer, picture: (source: string) => HTMLImageElement | null): HTMLCanvasElement {
  const key = `${faces}:${JSON.stringify(layer)}`;
  const kept = layerDrawings.get(key);
  if (kept !== undefined) {
    layerDrawings.delete(key);
    layerDrawings.set(key, kept);
    return kept;
  }
  const made = surface(WIDTH, HEIGHT);
  const context = made.getContext("2d")!;
  if (layer.kind === "text") {
    // On a surface only as big as the words and their shadow, so typing keeps up.
    const box = edgesOf(cornersOf(layer, picture));
    const room = Math.ceil((layer.stroke?.width ?? 0) + (layer.shadow === undefined ? 0 : layer.shadow.size * 1.5 + layer.shadow.distance) + layer.size * 0.3) + 8;
    const [x, y] = [Math.floor(box.l) - room, Math.floor(box.t) - room];
    const [w, h] = [Math.ceil(box.r - x) + room, Math.ceil(box.b - y) + room];
    const part = surface(w, h);
    drawLayer(part.getContext("2d") as unknown as DrawContext, { ...layer, x: layer.x - x, y: layer.y - y }, { picture, canvas: surface }, w, h);
    context.drawImage(part, x, y);
  } else drawLayer(context as unknown as DrawContext, layer, { picture, canvas: surface }, WIDTH, HEIGHT);
  if (layer.kind === "text" || picture(layer.source) !== null) {
    layerDrawings.set(key, made);
    if (layerDrawings.size > 32) layerDrawings.delete(layerDrawings.keys().next().value!);
  }
  return made;
}

/**
 * Each layout drawn whole, kept (Sphe, Nov 4: switching versions should be
 * "a lot more instant"): the canvas and the version tiles show a layout drawn
 * once, so moving between versions is a copy, not the adjustments worked out
 * again. Only a drawing with all its pictures in is kept; the last dozen.
 */
const drawings = new Map<string, HTMLCanvasElement>();
export function drawingOf(design: Design, picture: (source: string) => HTMLImageElement | null): HTMLCanvasElement {
  const key = `${faces}:${JSON.stringify(design)}`;
  const kept = drawings.get(key);
  if (kept !== undefined) {
    drawings.delete(key);
    drawings.set(key, kept);
    return kept;
  }
  const made = surface(WIDTH, HEIGHT);
  const context = made.getContext("2d")!;
  context.fillStyle = "#000";
  context.fillRect(0, 0, WIDTH, HEIGHT);
  for (const layer of design.layers) if (!layer.hidden && layer.opacity > 0) context.drawImage(layerDrawing(layer, picture), 0, 0);
  if (design.layers.every((layer) => layer.kind !== "image" || layer.hidden || picture(layer.source) !== null)) {
    drawings.set(key, made);
    if (drawings.size > 12) drawings.delete(drawings.keys().next().value!);
  }
  return made;
}
