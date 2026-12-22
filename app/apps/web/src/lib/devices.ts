// A page, including its media players, event stream and saves, talks to exactly one
// computer for its lifetime. The id travels in the URL so tabs and Back don't share a
// mutable destination. Only the desktop has a local server (null). Account operations
// and the personal device directory always stay with the client.

export interface Device {
  machine: string;
  name: string;
  kind: "desktop" | "laptop" | "server" | null;
  model: string | null;
  online: boolean | null;
  persistent: boolean;
  build: string | null;
}

export interface Directory {
  local: string | null;
  devices: Device[];
}

/**
 * The oldest nightly this UI works with. The website is one UI for computers on any nightly, so one before this is
 * asked to update rather than left to fail at whatever it's missing. scripts/web-fits.ts finds it for each deploy, from
 * 151 on; a UI built without it (a desktop's own) takes 151.
 */
export const OLDEST = Number(import.meta.env.VITE_OLDEST ?? 151);

/** Whether a computer's Edit is too old for this UI. One run from source isn't a nightly, and is the newest there is. */
export function tooOld(device: Pick<Device, "build">): boolean {
  const number = /^nightly-(\d+)$/u.exec(device.build ?? "")?.[1];
  return number !== undefined && Number(number) < OLDEST;
}

export type Machine = string | null;

export const hosted = typeof location !== "undefined" && location.hostname === "edit.spheceo.com";
export const validMachine = (id: string) => /^[a-zA-Z0-9_-]{8,64}$/u.test(id);

export function selection(search: string): Machine {
  const ids = new URLSearchParams(search).getAll("machine");
  if (ids.length === 0) return null;
  // An invalid or ambiguous address must open the picker, never a local project.
  return ids.length === 1 && validMachine(ids[0]) ? ids[0] : "";
}

export const selected = typeof location === "undefined" ? null : selection(location.search);

export function machinePath(path: string, machine = selected): string {
  if (machine === null || !/^\/(?:api|fonts|v1\/3dtiles)\//u.test(path)) return path;
  if (!validMachine(machine)) throw new Error("Choose a computer to continue.");
  const prefix = "/api/devices/" + machine;
  if (path.startsWith(prefix + "/")) return path;
  if (path.startsWith("/api/devices/")) throw new Error("This request belongs to a different computer.");
  return prefix + path;
}

export async function machineFetch(path: string, init?: RequestInit, machine = selected) {
  return fetch(machinePath(path, machine), init);
}

export function pageOn(path: string, machine = selected): string {
  if (machine === null && !path.includes("?")) return path;
  const url = new URL(path, "https://edit.spheceo.com");
  if (machine === null) url.searchParams.delete("machine");
  else url.searchParams.set("machine", machine);
  return url.pathname + url.search + url.hash;
}

/** An address that names no valid computer: the list to choose from, rather than whichever comes first. */
export const CHOOSE: Machine = "";

/** A full navigation on a change of machine retires the old store, timers, decoders and socket together. */
export function switchMachine(machine: Machine, path = "/", replace = false) {
  const url = pageOn(path, machine);
  if (replace) window.location.replace(url);
  else window.location.assign(url);
}

export async function directory(signal?: AbortSignal): Promise<Directory> {
  const answer = await fetch("/api/devices", { signal, cache: "no-store" });
  const body = await answer.json();
  if (!answer.ok || !Array.isArray(body.devices)) throw new Error(body?.error ?? "Couldn’t load your computers.");
  return body as Directory;
}

/** Takes a computer off the person's list. Edit opened there again puts it back. */
export async function forgetDevice(machine: string): Promise<void> {
  const answer = await fetch("/api/devices/" + machine, { method: "DELETE" });
  if (answer.ok) return;
  const body = await answer.json().catch(() => null) as { error?: string } | null;
  throw new Error(body?.error ?? "Couldn’t remove that computer.");
}

/** The computer last picked by hand on this browser: where the website opens while it's online. */
const PICKED = "edit.web.computer";
export const rememberPick = (machine: Machine) => { if (machine) localStorage.setItem(PICKED, machine); };

/**
 * Where the website opens when its address names no computer: the one last picked here while it's reachable, else the
 * first online one, else the first whose state isn't known. One whose Edit is too old only when they all are. Null:
 * every one is offline.
 */
export function firstComputer(list: Directory): string | null {
  const answering = list.devices.filter((device) => device.online !== false);
  const current = answering.filter((device) => !tooOld(device));
  const reachable = current.length > 0 ? current : answering;
  const last = localStorage.getItem(PICKED);
  return (reachable.find((device) => device.machine === last && device.online) ?? reachable.find((device) => device.online) ?? reachable[0])?.machine ?? null;
}

/** The one computer of theirs called `name`; none when two share it. */
export function deviceNamed(list: Directory | null, name: string): Device | null {
  const found = list?.devices.filter((device) => device.name === name) ?? [];
  return found.length === 1 ? found[0]! : null;
}

export function deviceFor(list: Directory, machine: Machine): Device | undefined {
  return list.devices.find((device) => device.machine === (machine ?? list.local));
}

export function clientTarget(list: Directory, device: Device): Machine {
  return list.local === device.machine ? null : device.machine;
}
