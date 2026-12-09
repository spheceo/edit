// This computer, as accounts' Computers page knows it (`reviews:checkIn`): a stable id
// and its name. The id hashes the Mac's hardware UUID (`IOPlatformUUID`), so
// Edit and Writer on one Mac are one computer; Writer works it out the same
// way (`src-tauri/src/machine.rs`). Linux (`edit serve`) uses /etc/machine-id;
// failing both, the host name. Only the hash leaves it.

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import * as fs from "node:fs";
import { hostname } from "node:os";

let cached: string | null = null;

/** The computer's id: the first 24 hex characters of SHA-256 of `spheceo-machine:<hardware id>`. */
export function id(): string {
  cached ??= hashed(hardwareId());
  return cached;
}

/** The computer's own name ("Sphe's MacBook Pro"), else its host name. */
export function name(): string {
  try {
    const named = execFileSync("scutil", ["--get", "ComputerName"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
    if (named !== "") return named.slice(0, 80);
  } catch {
    // Not a Mac.
  }
  return hostname().slice(0, 80) || "this computer";
}

export function hashed(hardware: string): string {
  return createHash("sha256").update(`spheceo-machine:${hardware}`).digest("hex").slice(0, 24);
}

/** `"IOPlatformUUID" = "…"` in ioreg's answer. */
export function platformUuid(ioreg: string): string | null {
  const line = ioreg.split("\n").find((one) => one.includes('"IOPlatformUUID"'));
  const value = line?.split("=")[1]?.trim().replace(/^"|"$/g, "");
  return value ? value : null;
}

function hardwareId(): string {
  try {
    const uuid = platformUuid(execFileSync("ioreg", ["-rd1", "-c", "IOPlatformExpertDevice"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }));
    if (uuid !== null) return uuid;
  } catch {
    // Not a Mac.
  }
  try {
    const machine = fs.readFileSync("/etc/machine-id", "utf8").trim();
    if (machine !== "") return machine;
  } catch {
    // No machine-id.
  }
  return hostname() || "unknown";
}

// What the computer is, for the phone's icon (tunnel.ts `/remote/hello`, the relay's device list): a laptop, a
// desktop, or a server, and its model. A Mac by `sysctl hw.model` ("MacBookPro18,3"; Apple Silicon since the M2
// says "Mac14,2" for laptops and desktops alike, so a battery, `pmset -g batt`, settles it). Linux by its DMI chassis
// type; a virtual machine, or one with no screen connected, counts as a server. Read once, in the background, never
// on the server's thread; unknown is said as null, never guessed.

export type Kind = "laptop" | "desktop" | "server";
export interface Hardware {
  kind: Kind | null;
  model: string | null;
}

/** SMBIOS chassis types (DMTF DSP0134 7.4.1): portable ones, and those made for racks and server rooms. */
const LAPTOP_CHASSIS = new Set([8, 9, 10, 11, 14, 30, 31, 32]);
const SERVER_CHASSIS = new Set([17, 23, 25, 28, 29]);
/** What a board maker leaves in `product_name` when it names nothing. */
const NO_MODEL = /^(to be filled by o\.?e\.?m\.?|system product name|default string|not applicable|none|unknown|o\.e\.m\.?)$/iu;

/** A Mac's kind from its `hw.model` and whether it has a battery. */
export function macKind(model: string | null, battery: boolean | null): Kind | null {
  if (model?.startsWith("MacBook")) return "laptop";
  if (battery !== null) return battery ? "laptop" : "desktop";
  return model === null ? null : "desktop";
}

/** A Linux machine's kind from its chassis type, whether it's virtual, and whether any screen is connected. */
export function linuxKind(chassis: number | null, virtual: boolean, screen: boolean | null): Kind | null {
  if (chassis !== null && LAPTOP_CHASSIS.has(chassis)) return "laptop";
  if (virtual || (chassis !== null && SERVER_CHASSIS.has(chassis)) || screen === false) return "server";
  return chassis === null && screen === null ? null : "desktop";
}

/** `product_name` as a model, or null for a board maker's placeholder. */
export function linuxModel(product: string | null): string | null {
  const named = product?.trim() ?? "";
  return named === "" || NO_MODEL.test(named) ? null : named.slice(0, 80);
}

async function output(command: string[]): Promise<string | null> {
  try {
    const child = Bun.spawn(command, { stdin: "ignore", stdout: "pipe", stderr: "ignore" });
    // Ends with the command, or killed after three seconds.
    const timer = setTimeout(() => child.kill(), 3_000);
    const [text, code] = await Promise.all([new Response(child.stdout).text(), child.exited]);
    clearTimeout(timer);
    return code === 0 ? text.trim() : null;
  } catch {
    return null;
  }
}

async function read(file: string): Promise<string | null> {
  try {
    return (await fs.promises.readFile(file, "utf8")).trim();
  } catch {
    return null;
  }
}

async function readHardware(): Promise<Hardware> {
  if (process.platform === "darwin") {
    const model = (await output(["/usr/sbin/sysctl", "-n", "hw.model"])) || null;
    const batt = model?.startsWith("MacBook") ? null : await output(["/usr/bin/pmset", "-g", "batt"]);
    return { kind: macKind(model, batt === null ? null : batt.includes("InternalBattery")), model };
  }
  if (process.platform === "linux") {
    const chassis = Number.parseInt((await read("/sys/class/dmi/id/chassis_type")) ?? "", 10);
    const cpu = (await read("/proc/cpuinfo")) ?? "";
    const virtual = /^flags\s*:.*\bhypervisor\b/mu.test(cpu) || (await read("/sys/hypervisor/type")) !== null;
    let screen: boolean | null = null;
    try {
      const outputs = (await fs.promises.readdir("/sys/class/drm")).filter((one) => /^card\d+-/u.test(one));
      const states = await Promise.all(outputs.map((one) => read(`/sys/class/drm/${one}/status`)));
      screen = states.some((state) => state === "connected");
    } catch {
      // No DRM here: not known.
    }
    return { kind: linuxKind(Number.isFinite(chassis) ? chassis : null, virtual, screen), model: linuxModel(await read("/sys/class/dmi/id/product_name")) };
  }
  return { kind: null, model: null };
}

let hardwareRead: Promise<Hardware> | null = null;

/** What this computer is: read once, then the same answer. */
export function hardware(): Promise<Hardware> {
  hardwareRead ??= readHardware().catch(() => ({ kind: null, model: null }));
  return hardwareRead;
}

// How Edit's words name this machine to the people using it: a Mac as one, Linux as "this computer".
const MAC = process.platform === "darwin";
export const THIS_MACHINE = MAC ? "this Mac" : "this computer";
export const THE_MACHINE = MAC ? "the Mac" : "the computer";
export const ANOTHER_MACHINE = MAC ? "another Mac" : "another computer";
export const THEIR_MACHINE = MAC ? "their Mac" : "their computer";
export const FILE_MANAGER = MAC ? "Finder" : "Files";
