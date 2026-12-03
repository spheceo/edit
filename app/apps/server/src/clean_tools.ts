// MCP tools for the in-app agent: `clean_detect` and `clean_footage`.
//
// Gives Opus (and any MCP client) 1-to-1 parity with `edit clean`:
// - `clean_detect` lists detected logos, watermarks, and burned-in subtitles
//   (with timestamps, boxes, and any saved options/routing stats).
// - `clean_footage` runs or updates chunked cleaning (`method: auto` by default,
//   plus targeted `ranges` like `subs1@0:48-0:55=smooth` or `=keep`, per-detection
//   `overrides`, and manual `add` regions). Only the changed ~15 s chunk re-renders.

import {
  cleanProjectMedia,
  detectProjectMedia,
  parseCleanDevice,
  parseCleanEncoder,
  parseCleanMethod,
  parseCustomRegionSpec,
  parseOverrideSpec,
  parseRangeSpec,
  type CleanProjectArgs,
} from "./clean.ts";
import { registerTool, text } from "./mcp/registry.ts";
import type { CleanCustomRegion, CleanMethod, CleanRangeOverride, CleanSmoothOptions } from "./native/index.ts";

function stringList(v: unknown): string[] | undefined {
  if (!Array.isArray(v)) return undefined;
  return v.filter((x): x is string => typeof x === "string" && x.trim().length > 0);
}

function parseOverrides(v: unknown): [string, CleanMethod][] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out: [string, CleanMethod][] = [];
  for (const item of v) {
    if (typeof item === "string") {
      out.push(parseOverrideSpec(item));
    } else if (typeof item === "object" && item !== null) {
      const rec = item as Record<string, unknown>;
      if (typeof rec.selector === "string" && typeof rec.method === "string") {
        out.push([rec.selector, parseCleanMethod(rec.method)]);
      }
    }
  }
  return out;
}

function parseRanges(v: unknown): CleanRangeOverride[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out: CleanRangeOverride[] = [];
  for (const item of v) {
    if (typeof item === "string") {
      out.push(parseRangeSpec(item));
    } else if (typeof item === "object" && item !== null) {
      const rec = item as Record<string, unknown>;
      if (typeof rec.start === "number" && typeof rec.method === "string") {
        const end = typeof rec.end === "number" ? rec.end : Number.POSITIVE_INFINITY;
        out.push({
          start: rec.start,
          end,
          ...(typeof rec.selector === "string" ? { selector: rec.selector } : {}),
          method: parseCleanMethod(rec.method),
        });
      }
    }
  }
  return out;
}

function parseAddRegions(v: unknown): CleanCustomRegion[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out: CleanCustomRegion[] = [];
  for (const item of v) {
    if (typeof item === "string") {
      out.push(parseCustomRegionSpec(item));
    } else if (typeof item === "object" && item !== null) {
      const rec = item as Record<string, unknown>;
      const box = Array.isArray(rec.box) ? rec.box : Array.isArray(rec.bbox) ? rec.bbox : null;
      if (box === null || box.length !== 4 || box.some((n) => typeof n !== "number" || !Number.isFinite(n))) {
        throw new Error("each add entry needs box: [x0, y0, x1, y1]");
      }
      const start = typeof rec.from === "number" ? rec.from : typeof rec.start === "number" ? rec.start : null;
      const end = typeof rec.to === "number" ? rec.to : typeof rec.end === "number" ? rec.end : null;
      const method = typeof rec.method === "string" ? parseCleanMethod(rec.method) : null;
      out.push({
        bbox: [box[0] as number, box[1] as number, box[2] as number, box[3] as number],
        ...(start !== null ? { start } : {}),
        ...(end !== null ? { end } : {}),
        ...(method !== null ? { method } : {}),
        ...(typeof rec.id === "string" ? { id: rec.id } : {}),
      });
    }
  }
  return out;
}

function parseSmooth(v: unknown): CleanSmoothOptions | undefined {
  if (typeof v !== "object" || v === null) return undefined;
  const rec = v as Record<string, unknown>;
  const out: CleanSmoothOptions = {};
  if (typeof rec.expand === "number") out.expand = rec.expand;
  if (typeof rec.feather === "number") out.feather = rec.feather;
  if (typeof rec.border_blur === "number") out.border_blur = rec.border_blur;
  if (typeof rec.temporal_radius === "number") out.temporal_radius = rec.temporal_radius;
  if (typeof rec.texture_radius === "number") out.texture_radius = rec.texture_radius;
  if (typeof rec.texture_strength === "number") out.texture_strength = rec.texture_strength;
  return Object.keys(out).length > 0 ? out : undefined;
}

registerTool("clean_detect", async ({ app, args, projectId }) => {
  const items = await detectProjectMedia(app, projectId, {
    media: typeof args.media === "string" ? args.media : undefined,
    force: args.force === true,
  });
  return text(JSON.stringify({ items }, null, 2));
});

registerTool("clean_footage", async ({ app, args, projectId }) => {
  const req: CleanProjectArgs = {
    media: typeof args.media === "string" ? args.media : undefined,
    only: stringList(args.only),
    keep: stringList(args.keep),
    method: typeof args.method === "string" ? parseCleanMethod(args.method) : undefined,
    overrides: parseOverrides(args.overrides),
    ranges: parseRanges(args.ranges),
    add: parseAddRegions(args.add),
    smooth: parseSmooth(args.smooth),
    subsExpand: typeof args.subs_expand === "number" && Number.isFinite(args.subs_expand) && args.subs_expand >= 0 ? Math.round(args.subs_expand) : undefined,
    model: typeof args.model === "string" ? args.model : undefined,
    threads: typeof args.threads === "number" ? args.threads : undefined,
    device: typeof args.device === "string" ? parseCleanDevice(args.device) : undefined,
    encoder: typeof args.encoder === "string" ? parseCleanEncoder(args.encoder) : undefined,
    reset: args.reset === true,
    chunkSeconds: typeof args.chunk_seconds === "number" ? args.chunk_seconds : undefined,
  };
  const items = await cleanProjectMedia(app, projectId, req);
  return text(JSON.stringify({ items }, null, 2));
});
