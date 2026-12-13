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

// Repeated audit warnings can fill the agent's context. Keep every value,
// with common fields once per group and explicit columns for everything else.
export function compactReport(text: string): string {
  if (!text.startsWith("{")) return text;
  let report;
  try { report = JSON.parse(text); } catch { return text; }
  const issues = report?.audit?.issues;
  if (!Array.isArray(issues) || !issues.length) return text;
  const groups = new Map<string, Args[]>();
  for (const issue of issues) {
    if (!issue || typeof issue.kind !== "string") return text;
    const key = JSON.stringify([issue.kind, Object.keys(issue)]);
    const group = groups.get(key) ?? [];
    group.push(issue);
    groups.set(key, group);
  }
  const tables = [];
  for (const group of groups.values()) {
    const first = group[0]!;
    const columns = Object.keys(first).filter((key) => group.some((row) => row[key] !== first[key]));
    const common = Object.fromEntries(Object.entries(first).filter(([key]) => !columns.includes(key)));
    tables.push({ common, columns, rows: group.map((row) => columns.map((key) => row[key])) });
  }
  delete report.audit.issues;
  report.audit.issue_count = issues.length;
  report.audit.issue_tables = tables;
  const compact = JSON.stringify(report);
  return compact.length < text.length ? compact : text;
}

export async function buildEditStage({ app, args, projectId, caller, signal }: ToolCall): Promise<Content[]> {
  for (const key of Object.keys(args)) {
    if (!["base_rev", "operations", "masks", "subtitles", "levels", "sounds", "review_frames", "finish", "project_id"].includes(key)) {
      throw new Error(`Unknown stage field ${key}. Nothing saved.`);
    }
  }
  const before = app.store.get(projectId);
  // The last review may race a render upload. Like finish_edit it always
  // checks the latest edit. Never transfer creative decisions to a new revision.
  const reviewOnly = Object.keys(args).every((key) => ["project_id", "base_rev", "review_frames", "finish"].includes(key));
  if (!before || !Number.isSafeInteger(args.base_rev) || (!reviewOnly && before.rev !== args.base_rev)) throw new Error(`Read get_edit_context again: base_rev must match the current revision (${before?.rev ?? "missing"}). Nothing saved.`);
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
  if (before.rev !== args.base_rev) output.push({ type: "text", text: `Reviewing current revision ${before.rev} instead of requested ${args.base_rev}. Recheck that the selected frames still cover your intended shots.` });
  let step = 0;
  running.add(projectId);
  try {
    signal?.throwIfAborted();
    if (ids.length) await prepareSounds(app, ids);
    if (app.store.get(projectId)?.rev !== before.rev) throw new Error("Project changed while preparing sounds. Read get_edit_context again.");
    for (const [tool, input] of steps) {
      signal?.throwIfAborted();
      const response = await call(app, tool, input, projectId, signal, caller, true);
      if (tool === "review_edit" || tool === "finish_edit") {
        const report = response[0];
        if (report?.type !== "text" || JSON.parse(report.text).rev !== app.store.get(projectId)?.rev) {
          throw new Error("The edit changed during the audit. Review the latest revision.");
        }
      }
      for (const item of response) output.push(item.type === "text" ? { ...item, text: `[${step + 1}] ${tool}: ${compactReport(item.text)}` } : item);
      step++;
    }
    const live = app.store.get(projectId);
    if (!live || frames.some((f) => f >= duration(live.project))) throw new Error("A review frame is past the resulting timeline. Review the saved changes at valid frames.");
    const fps = rate(live.project);
    const sheet = await call(app, "contact_sheet", { times: frames.map((f) => (f + 0.5) / fps) }, projectId, signal, caller, true);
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
