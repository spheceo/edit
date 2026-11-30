import type { ExportSteps } from "@edit/types/export_steps";

/** What the share chip reads. A script share keeps its own stage. */
export interface FaceJob {
  name: string;
  kind?: string;
  state: string;
  progress: number;
  waiting?: string;
  phase?: string;
  stage?: string;
  error?: string;
  /** Its steps and their times, while it's queued or running (the server's export_steps.ts). */
  steps?: ExportSteps;
}

export function capitalize(text: string): string {
  return text === "" ? text : `${text.charAt(0).toUpperCase()}${text.slice(1)}`;
}

/** The one line under Exports, when a single edit is queued or still preparing. A script share, and an encode already reporting frames, keep the name. */
export function activityLine(job: FaceJob): string | null {
  if (job.kind === "script") return null;
  if (job.state === "queued") return job.waiting ?? "waiting for the renderer";
  if (job.state === "running" && typeof job.phase === "string" && job.phase !== "") return job.phase;
  return null;
}

/** Settings → Exports. `shown` is the folder with home as `~`. */
export function folderDetail(chosen: boolean, shown: string): string {
  return chosen ? `Exports go to ${shown}.` : `Not chosen yet. Exports go to ${shown} until you pick a folder.`;
}

/** The row's chip. "exporting" with no count is still just Sharing; a named stage is said. */
export function shareChip(stage: string): string {
  if (stage === "exporting") return "Sharing";
  if (stage === "cancelling") return "Cancelling…";
  return capitalize(stage);
}

/** What the Share dialog says under its settings, from the export as the editor heard it and the server's share. */
export type ShareStatus =
  | { kind: "progress"; text: string }
  | { kind: "share-failed"; error: string }
  | { kind: "export-failed"; error: string | null }
  | { kind: "cancelled" }
  | { kind: "up" }
  /** An Export (this computer only) that's done: its file. */
  | { kind: "saved"; path: string }
  | { kind: "none" };

/**
 * The Share dialog's line: the export's progress while it runs, then the
 * share's (`sharing`, the server's line); how the last share stands after.
 * "Up on the link" only once the server says the version is published
 * (`share.state === "done"`): the export finishing is not the share (the
 * Nov 8 audit, 2c.1: it said "Up on the link" before the copy, the upload
 * and the publish, whose failures then came only by polling). `only`: the
 * export under way or just done was asked for by itself (Export), so its end
 * is the end, and what an earlier share left isn't said over it.
 */
export function shareStatus(given: {
  exportState: { state: string; progress: number; path?: string; waiting?: string; phase?: string; error?: string } | null;
  sharing: string | null;
  share: { state: "running" | "done" | "failed"; error?: string } | null;
  linked: boolean;
  stopped: boolean;
  only?: boolean;
}): ShareStatus {
  const { exportState, sharing, share } = given;
  if (exportState?.state === "queued") return { kind: "progress", text: exportState.waiting ? `Export queued · ${exportState.waiting}` : "Export queued · you can keep editing" };
  if (exportState?.state === "running") return { kind: "progress", text: exportState.phase ? capitalize(exportState.phase) : `Exporting… ${Math.round(exportState.progress * 100)}%` };
  if (sharing) return { kind: "progress", text: `${capitalize(sharing)}…` };
  if (given.only === true) {
    if (exportState?.state === "done" && exportState.path) return { kind: "saved", path: exportState.path };
    if (exportState?.state === "failed") return { kind: "export-failed", error: exportState.error ?? null };
    if (given.stopped || exportState?.state === "cancelled") return { kind: "cancelled" };
    return { kind: "none" };
  }
  if (share?.state === "failed") return { kind: "share-failed", error: share.error ?? "The share stopped" };
  if (exportState?.state === "failed") return { kind: "export-failed", error: exportState.error ?? null };
  if (given.stopped || exportState?.state === "cancelled") return { kind: "cancelled" };
  if (share?.state === "done" && given.linked) return { kind: "up" };
  return { kind: "none" };
}

/** A path on the computer running Edit as it's shown: the home folder as `~` (`home` null: as it is). */
export function shownPath(path: string, home: string | null): string {
  if (home && (path === home || path.startsWith(`${home}/`))) return `~${path.slice(home.length)}`;
  return path;
}
