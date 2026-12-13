// One creative stage per request. Prepare independent sound downloads together,
// commit the timeline plan atomically, then run dependent passes in order.
// Each completed pass is kept and reported even when the next one fails.
// The same MCP dispatcher enforces channel, caller and project restrictions.
import * as diag from "./diag.ts";
import { isBug } from "./guard.ts";
import { prepareSounds } from "./library.ts";
import { call } from "./mcp/index.ts";
import { Refused, type Content, type ToolCall } from "./mcp/registry.ts";
import { duration, fps as rate } from "./project.ts";

type Args = Record<string, unknown>;
const running = new Set<string>();

function object(value: unknown, label: string): Args {
  if (!value || typeof value !== "object" || Array.isArray(value) || "project_id" in value) throw new Error(`${label} needs an object for this project`);
  return value as Args;
}

function list(value: unknown, label: string): Args[] {
  if (value === undefined) return [];
  if (!Array.isArray(value)) throw new Error(`${label} must be a list`);
  return value.map((item, i) => object(item, `${label}[${i}]`));
}

export async function buildEditStage({ app, args, projectId, caller, signal }: ToolCall): Promise<Content[]> {
  for (const key of Object.keys(args)) {
    if (!["base_rev", "operations", "masks", "subtitles", "levels", "sounds", "review_frames", "finish", "project_id"].includes(key)) {
      throw new Error(`Unknown stage field ${key}. Nothing saved.`);
    }
  }
  const before = app.store.get(projectId);
  if (!before || before.rev !== args.base_rev) throw new Error("Read get_edit_context again: the stage needs the current base_rev. Nothing saved.");
  if (running.has(projectId)) throw new Error("A stage is already running on this edit.");
  const operations = list(args.operations, "operations");
  const masks = list(args.masks, "masks");
  const sounds = list(args.sounds, "sounds");
  const ids = sounds.map(({ id }) => {
    if (typeof id !== "string" || !id) throw new Error("Every sound needs its library id");
    return id;
  });
  if (masks.some((m) => typeof m.media_id !== "string" || !Array.isArray(m.masks))) throw new Error("Each source needs media_id and its complete masks list");
  if (new Set(masks.map((m) => m.media_id)).size !== masks.length) throw new Error("Combine masks for each source into one list");
  const frames = args.review_frames;
  if (!Array.isArray(frames) || frames.length < 1 || frames.length > 24 || frames.some((f) => !Number.isSafeInteger(f) || f < 0)) {
    throw new Error("Choose 1–24 review_frames in the resulting timeline");
  }
  if (args.finish !== undefined && typeof args.finish !== "boolean") throw new Error("finish must be a boolean");
  const steps: [string, Args][] = [];
  if (operations.length) steps.push(["apply_edit_plan", { base_rev: before.rev, operations }]);
  for (const mask of masks) steps.push(["media_masks", mask]);
  if (args.subtitles !== undefined) steps.push(["add_subtitles", { ...object(args.subtitles, "subtitles"), missing_only: true }]);
  if (args.levels !== undefined) steps.push(["level_footage", { ...object(args.levels, "levels"), only_untouched: true }]);
  for (const sound of sounds) steps.push(["add_from_library", sound]);
  steps.push([args.finish ? "finish_edit" : "review_edit", {}]);
  const output: Content[] = [];
  let step = 0;
  running.add(projectId);
  try {
    signal?.throwIfAborted();
    if (ids.length) await prepareSounds(app, ids);
    if (app.store.get(projectId)?.rev !== before.rev) throw new Error("Project changed while preparing sounds. Read get_edit_context again.");
    for (const [tool, input] of steps) {
      signal?.throwIfAborted();
      const response = await call(app, tool, input, projectId, signal, caller);
      for (const item of response) output.push(item.type === "text" ? { ...item, text: `[${step + 1}] ${tool}: ${item.text}` } : item);
      step++;
    }
    const live = app.store.get(projectId);
    if (!live || frames.some((f) => f >= duration(live.project))) throw new Error("A review frame is past the resulting timeline. Review the saved changes at valid frames.");
    const fps = rate(live.project);
    const sheet = await call(app, "contact_sheet", { times: frames.map((f) => (f + 0.5) / fps) }, projectId, signal, caller);
    if (!sheet.some((item) => item.type === "image")) throw new Error("No review image returned. Inspect the saved changes again.");
    if (app.store.get(projectId)?.rev !== live.rev) throw new Error("Timeline changed during review. Recheck the current revision.");
    return [...output, ...sheet];
  } catch (error) {
    if (isBug(error)) throw error;
    const message = `${step} of ${steps.length} steps completed. Stopped at ${steps[step]?.[0] ?? "visual review"}: ${diag.messageOf(error)}. Check the current edit before retrying only unfinished work.`;
    throw new Refused(message, [{ type: "text", text: message }, ...output, ...(error instanceof Refused ? error.content : [])]);
  } finally {
    running.delete(projectId);
  }
}
