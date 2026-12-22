// The build each of the person's computers is on, and updating them from here (Settings → Computers, the website's "Update
// Edit on Mini" page). Sphe, Dec 22: "update all your online machines in settings and also see what nightly your
// machines are on". Each is asked at its own /api/update (crates/edit-server/src/update.rs), through the desktop's
// server or the website's Worker, every minute while something shows them, and every 1.5 s through an update. The
// desktop's own is lib/update.ts, as its page reloads into the new build.
//
// An update that's in waits for that computer's agent turns before it starts again. It then answers nothing for a few
// seconds, and is done when it answers as another build.

import { useEffect } from "react";
import { create } from "zustand";

import { machineFetch, type Machine } from "./devices";
import { installUpdate, useUpdate, watchUpdates, type UpdateChannel, type UpdateStatus } from "./update";

export interface Build {
  status: UpdateStatus | null;
  /** The build being updated from, while an update is underway. */
  from: string | null;
  problem: string | null;
}

interface Asked extends Build {
  at: number;
  answeredAt: number;
  /** When it said its update is in, while it keeps answering: it waits for its agent. */
  inAt: number;
}

const NONE: Asked = { status: null, from: null, problem: null, at: 0, answeredAt: 0, inAt: 0 };
const TICK_MS = 1_500;
const IDLE_MS = 60_000;
/** How long to wait for the new version before giving up on it. */
const PATIENCE_MS = 120_000;
/** Answering for this long after its update went in: held by its agent, not starting again. */
const HELD_MS = 5_000;

export const useBuilds = create<Record<string, Asked>>(() => ({}));
const kept = (machine: string) => useBuilds.getState()[machine] ?? NONE;
const keep = (machine: string, next: Partial<Asked>) => useBuilds.setState({ [machine]: { ...kept(machine), ...next } });

async function said(machine: string, method: "GET" | "POST" | "PUT", path = "/api/update", body?: unknown): Promise<UpdateStatus> {
  const answer = await machineFetch(path, {
    method, cache: "no-store", signal: AbortSignal.timeout(20_000),
    ...(body === undefined ? {} : { headers: { "content-type": "application/json" }, body: JSON.stringify(body) }),
  }, machine);
  const read = await answer.json().catch(() => null) as (UpdateStatus & { error?: string }) | null;
  if (!answer.ok || typeof read?.current !== "string") throw new Error(read?.error ?? "That computer didn’t answer.");
  return read;
}

function heard(machine: string, status: UpdateStatus) {
  const { from, inAt, problem } = kept(machine);
  const now = Date.now();
  const over = from !== null && (status.current !== from || status.phase === "idle");
  keep(machine, {
    status, answeredAt: now,
    from: over ? null : from ?? (status.phase === "idle" ? null : status.current),
    inAt: status.phase === "restarting" ? inAt || now : 0,
    problem: over ? (status.current === from ? status.error : null) : problem,
  });
}

const asking = new Set<string>();
async function ask(machine: string) {
  if (asking.has(machine)) return;
  asking.add(machine);
  keep(machine, { at: Date.now() });
  try {
    heard(machine, await said(machine, "GET"));
  } catch {
    // Starting again, or out of reach.
    const { from, answeredAt, status } = kept(machine);
    keep(machine, { inAt: 0 });
    if (from !== null && Date.now() - answeredAt > PATIENCE_MS) {
      keep(machine, { from: null, status: status && { ...status, phase: "idle", latest: null }, problem: "Didn’t come back after updating. Open Edit there again." });
    }
  } finally {
    asking.delete(machine);
  }
}

/** Keeps the builds of `machines` (null: this computer) fresh while mounted. */
export function useWatchBuilds(machines: Machine[]) {
  const all = machines.join(" ");
  useEffect(() => {
    if (machines.includes(null)) watchUpdates();
    const others = machines.filter((machine) => machine !== null);
    const look = () => {
      if (document.visibilityState === "hidden") return;
      for (const machine of others) if (kept(machine).from !== null || Date.now() - kept(machine).at >= IDLE_MS) void ask(machine);
    };
    look();
    const timer = window.setInterval(look, TICK_MS);
    return () => window.clearInterval(timer);
    // By their ids: the list is a new one at every look.
  }, [all]);
}

export function buildOn(machine: Machine, builds: Record<string, Build>, own: { status: UpdateStatus | null; from: string | null }): Build {
  return machine === null ? { ...own, problem: own.status?.error ?? null } : builds[machine] ?? NONE;
}

/** Whether a newer build is there to put on it. */
export const behind = ({ status, from }: Build) => status !== null && status.enabled && status.latest !== null && from === null && status.phase === "idle";

/** What an update underway is doing; null when none is. */
export function updating(build: Build): string | null {
  const { status, from } = build;
  if (!status || (from === null && status.phase === "idle")) return null;
  if (status.phase === "downloading") return `Updating… ${Math.round(status.progress * 100)}%`;
  const inAt = "inAt" in build ? (build as Asked).inAt : 0;
  return inAt > 0 && Date.now() - inAt > HELD_MS ? "Updates when its agent is done" : "Restarting…";
}

export async function updateOn(machine: Machine): Promise<void> {
  if (machine === null) return installUpdate();
  const { status } = kept(machine);
  if (!status || !behind(kept(machine))) return;
  keep(machine, { from: status.current, problem: null, answeredAt: Date.now(), status: { ...status, phase: "downloading", progress: 0, error: null } });
  try {
    heard(machine, await said(machine, "POST"));
  } catch (error) {
    keep(machine, { from: null, status, problem: error instanceof Error ? error.message : String(error) });
    // Updated meanwhile, from elsewhere: how it stands now says so.
    if (error instanceof Error && error.message === "Edit is up to date") {
      keep(machine, { problem: null });
      void ask(machine);
    }
  }
}

/** Puts `machines` on a channel. One that has a build waiting there takes it at once: picking Stable installs it. */
export async function chooseChannel(machines: Machine[], channel: UpdateChannel): Promise<void> {
  const all = await Promise.allSettled(machines.map(async (machine) => {
    if (machine !== null) {
      heard(machine, await said(machine, "PUT", "/api/update/channel", { channel }));
      return;
    }
    const answer = await fetch("/api/update/channel", { method: "PUT", headers: { "content-type": "application/json" }, body: JSON.stringify({ channel }) });
    const status = await answer.json() as UpdateStatus & { error?: string };
    if (!answer.ok) throw new Error(status.error ?? "Couldn’t change that.");
    useUpdate.setState({ status });
  }));
  // This computer last: its page reloads.
  await updateAll(machines.filter((_, at) => all[at]!.status === "fulfilled"));
  const failed = all.find((one) => one.status === "rejected");
  if (failed) throw failed.reason;
}

export async function updateAll(machines: Machine[]): Promise<void> {
  await Promise.all(machines.filter((machine) => machine !== null).map(updateOn));
  if (machines.includes(null)) await updateOn(null);
}
