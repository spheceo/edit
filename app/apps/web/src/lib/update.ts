// Self-update. The server asks the relay for new releases; one click has it
// download the new version and restart into it, and this page reloads once
// the new version answers (see crates/edit-server/src/update.rs).

import { create } from "zustand";

import { hosted, machineFetch, type Machine } from "./devices";
import { holdingFiles } from "./chatFiles";
import { useEditor } from "./store";

export type UpdateChannel = "nightly" | "stable";

export interface UpdateStatus {
  /** This build: "nightly-12", or "v0.0.0". */
  current: string;
  /** A newer build's tag ("v0.2.0", "nightly-13"), if there is one. */
  latest: string | null;
  /** Nightly offers every nightly as it's out; Stable, releases only. */
  channel: UpdateChannel;
  /** The newest release: there's a Stable to pick. Absent from builds before it was said. */
  stable?: string | null;
  phase: "idle" | "downloading" | "restarting";
  /** 0–1 while downloading. */
  progress: number;
  error: string | null;
  /** False for builds that don't update themselves (dev builds). */
  enabled: boolean;
}

export const useUpdate = create<{
  status: UpdateStatus | null;
  /** The version being updated from, while an update is underway. */
  from: string | null;
}>(() => ({ status: null, from: null }));

/** The server asks GitHub at most once a minute (an unchanged answer costs nothing). */
export const IDLE_POLL_MS = 60_000;
const BUSY_POLL_MS = 500;
/** How long to wait for the new version before giving up on it. */
export const RESTART_PATIENCE_MS = 120_000;

/** A status ask that takes longer counts as no answer: a server stuck starting held the page on "Restarting…" for good. */
const ASK_TIMEOUT_MS = 5_000;

/** Local and linked computers return the same update status for checks,
 * installs and channel changes. A restart page is never a build number. */
export async function updateRequest(machine: Machine, method: "GET" | "POST" | "PUT", channel?: UpdateChannel): Promise<UpdateStatus> {
  const path = method === "PUT" ? "/api/update/channel" : "/api/update";
  const answer = await machineFetch(path, {
    method, cache: "no-store", signal: AbortSignal.timeout(machine === null && method === "GET" ? ASK_TIMEOUT_MS : 20_000),
    ...(channel === undefined ? {} : { headers: { "content-type": "application/json" }, body: JSON.stringify({ channel }) }),
  }, machine);
  const read = await answer.json().catch(() => null) as UpdateStatus | null;
  if (!answer.ok || typeof read?.current !== "string") throw new Error(read?.error ?? "That computer didn’t answer.");
  return read;
}

let checking = false;
let timer: ReturnType<typeof setTimeout> | undefined;
let startedAt = 0;
/** The build this page was loaded from: a server answering as another (an update, however late) reloads it. */
let loadedBuild: string | null = null;

function schedule(ms: number) {
  clearTimeout(timer);
  timer = setTimeout(() => void poll(), ms);
}

async function poll() {
  if (checking) return;
  checking = true;
  const before = useUpdate.getState();
  const { from } = before;
  try {
    const status = await updateRequest(null, "GET");
    // A channel change or install that began after this read takes precedence.
    if (before !== useUpdate.getState()) return;
    loadedBuild ??= from ?? status.current;
    const updated = status.current !== loadedBuild;
    if (updated && !holdingFiles()) {
      // The new version is up (even after the wait below gave up on it); load its UI.
      location.reload();
      return;
    }
    // Files attached in a chat are only on this page: its reload waits, looking again each minute, until they've gone.
    useUpdate.setState(updated ? { status, from: null } : { status });
    if (!updated && from && status.phase === "idle") {
      useUpdate.setState({ from: null });
      if (status.error) useEditor.getState().toastError(status.error, "update Edit");
    }
  } catch {
    // Down while it restarts.
    if (from && before === useUpdate.getState() && Date.now() - startedAt > RESTART_PATIENCE_MS) {
      // Not "Restarting…" for good (Nov 1): the button offers the update again, and the page still reloads if the new version turns up.
      const status = useUpdate.getState().status;
      useUpdate.setState({ from: null, status: status && { ...status, phase: "idle", progress: 0 } });
      useEditor.getState().toast("Edit didn't come back after updating. Quit Edit and open it again.", "error");
    }
  } finally {
    checking = false;
    schedule(useUpdate.getState().from ? BUSY_POLL_MS : IDLE_POLL_MS);
  }
}

/** Mount once: keeps the update status fresh. */
export function watchUpdates() {
  if (!hosted && timer === undefined) void poll();
}

/** Downloads the newest version; the server restarts into it and the page reloads. */
export async function installUpdate() {
  const { status, from } = useUpdate.getState();
  if (!status?.latest || from) return;
  startedAt = Date.now();
  loadedBuild ??= status.current;
  useUpdate.setState({ from: status.current, status: { ...status, phase: "downloading", progress: 0, error: null } });
  try {
    useUpdate.setState({ status: await updateRequest(null, "POST") });
  } catch (error) {
    useUpdate.setState({ from: null, status: { ...status, phase: "idle" } });
    // Already up to date: updated meanwhile (from afar, or another window), the pill not yet gone, as this page asks
    // once a minute (Nov 5, JJ clicked it 29 s after a remote update and was told Edit couldn't update). Asked now
    // instead: the page reloads into the new version, or the pill goes.
    if (error instanceof Error && error.message === "Edit is up to date") {
      void poll();
      return;
    }
    useEditor.getState().toastError(error, "update Edit");
    return;
  }
  schedule(BUSY_POLL_MS);
}
