// The farm's boat.dev machines, set up by hand once (apps/server/src/farm/boat.ts runs them after: why each machine
// is forked once and signed in once, and how the pool scales, is at its top).
//
//   bun scripts/boat-farm.ts template        the template: Linux Edit (the newest nightly), Chrome and Mesa, `edit
//                                            host on`, signed out; saved as the snapshot `edit-farm-template`
//   bun scripts/boat-farm.ts add [N]         N new machines (default: up to 12 in all) from it, each signed in once by
//                                            device code (you approve each at accounts.spheceo.com/device), then stopped
//   bun scripts/boat-farm.ts on | off        this Mac drives the pool (its installed Edit, ~/.edit/farm/boat.json)
//   bun scripts/boat-farm.ts status          the pool, boat's limits, what the provider knows
//
// Once the $20 plan is paid (boat billing → the $20/month plan; nothing here works before: boat answers 402
// subscription_required), Sphe runs, from app/ on his Mac:
//   1. `~/.ascii/bin/boat limits --all`: canStart true, `large` available, 12 starts a minute.
//   2. `bun scripts/boat-farm.ts template` (about 10 minutes; prints each step). Check its last line says the
//      snapshot is saved, and `edit --version` on it printed the newest nightly.
//   3. `bun scripts/boat-farm.ts add 12`: for each machine it prints a code; open accounts.spheceo.com/device, sign
//      in as yourself (the farm pool is the admin's devices), type the code, agree. Each machine is its own device
//      there (and its own machine row on the farm): revoke or kick one alone.
//   4. `bun scripts/boat-farm.ts on`, then restart the installed Edit (or wait for the next nightly) so its server
//      starts the provider. `bun scripts/boat-farm.ts status` shows the pool; `edit machines` lists them as boat.
//   5. Try it: an export with `--on` nothing, while every Mac is busy: watch `status` resume machines, `edit tasks`
//      hand them chunks, and three minutes after the queue empties every machine stopped again. `boat list` must
//      show nothing running after that (boat stops any machine by itself an hour after its last extension anyway).
//   6. Check the bill a day later (`boat usage <id>`), and that the bench sandbox bx_rv382w22 is untouched.
// The template needs Edit's farm worker (agent 2) and `edit host on` / `edit login` (agent 1) in the nightly it
// installs: make it from a nightly that has them, and again (`template`, then `add` replaces nothing: delete the old
// machines first with `boat delete <id> --yes`) whenever the base system needs to change. Edit itself updates on
// each resume (farm/boat.ts `AFTER_RESUME`).

import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const BOAT = join(homedir(), ".ascii", "bin", "boat");
const PREFIX = "edit-farm-";
const TEMPLATE = "edit-farm-template";
const MOST = 12;
const HOME = join(homedir(), ".edit");

/** What the template's machine installs: Mesa's CPU drivers (wgpu draws on llvmpipe/lavapipe), Chrome (Linux Edit
 * renders effects in it), then Edit's newest nightly, its desktop pieces off, and Edit as a login service. */
const SETUP = [
  "set -eu",
  "sudo apt-get update -qq",
  "sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq curl ca-certificates mesa-vulkan-drivers libvulkan1 libgl1-mesa-dri libegl1 fonts-liberation",
  "curl -fsSL -o /tmp/chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb",
  "sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq /tmp/chrome.deb && rm -f /tmp/chrome.deb",
  "curl -fsSL https://raw.githubusercontent.com/spheceo/edit/main/install.sh | EDIT_VERSION=nightly sh",
  "~/.local/bin/edit --version",
  "~/.local/bin/edit host on",
].join(" && ");

function boat(args: string[], stream = false): { code: number; out: string } {
  const ran = spawnSync(BOAT, args, { encoding: "utf8", stdio: stream ? "inherit" : "pipe", env: { ...process.env, BOAT_NO_UPDATE: "1" } });
  return { code: ran.status ?? 1, out: `${ran.stdout ?? ""}${ran.stderr ?? ""}` };
}

function must(args: string[], what: string): Record<string, unknown> {
  const ran = boat([...args, "--json"]);
  const line = ran.out.trim().split("\n").reverse().find((one) => one.startsWith("{")) ?? "{}";
  const value = JSON.parse(line) as Record<string, unknown>;
  if (ran.code !== 0 || value.event === "error") throw new Error(`${what}: ${String(value.error ?? ran.out.trim()).split("\n")[0]}`);
  return value;
}

function run(id: string, script: string, timeout = 1200): void {
  console.log(`  $ ${script.length > 100 ? `${script.slice(0, 100)}…` : script}`);
  if (boat(["exec", id, "--timeout", String(timeout), "--stream", "--", "sh", "-c", script], true).code !== 0) throw new Error(`that failed on ${id}`);
}

function pool(): { id: string; name: string; state: string }[] {
  const value = must(["list", "--all"], "boat list");
  return (Array.isArray(value.sandboxes) ? (value.sandboxes as { id: string; name: string; state: string }[]) : []).filter((one) => one.name?.startsWith(PREFIX));
}

const idOf = (value: Record<string, unknown>): string => {
  const id = typeof value.id === "string" ? value.id : JSON.stringify(value).match(/"(bx_[a-z0-9]+)"/)?.[1];
  if (id === undefined) throw new Error(`boat didn't say the new sandbox's id: ${JSON.stringify(value).slice(0, 200)}`);
  return id;
};

function template(): void {
  if (pool().some((one) => one.name === TEMPLATE)) throw new Error(`${TEMPLATE} is there already: delete it first (boat delete <id> --yes)`);
  console.log(`Making ${TEMPLATE} (large, none of the account's secrets, nothing in from the internet)…`);
  const id = idOf(must(["new", "--type", "large", "--name", TEMPLATE, "--no-env", "--inbound", "boat-only", "--no-auto-stop"], "boat new"));
  run(id, SETUP);
  must(["stop", id], "boat stop");
  must(["snapshot", id, TEMPLATE], "boat snapshot");
  console.log(`Saved the snapshot ${TEMPLATE} (from ${id}). Next: bun scripts/boat-farm.ts add 12`);
}

function add(count: number): void {
  const names = new Set(pool().map((one) => one.name));
  const free = Array.from({ length: MOST }, (_, at) => `${PREFIX}${at + 1}`).filter((name) => !names.has(name));
  for (const name of free.slice(0, count)) {
    console.log(`\n${name}:`);
    const id = idOf(must(["new", "--from", TEMPLATE, "--type", "large", "--name", name, "--no-env", "--inbound", "boat-only", "--ttl", "3600"], "boat new"));
    // A machine id of its own (every fork has the template's /etc/machine-id, and Edit names a machine by it: machine.ts),
    // and which sandbox it is (farm/boat.ts `boatHere`: its machine row is `kind: "boat"`, named so).
    run(id, "sudo rm -f /etc/machine-id && sudo systemd-machine-id-setup >/dev/null", 60);
    run(id, `mkdir -p ~/.edit/farm && printf '{"sandbox":"%s","name":"%s"}\\n' ${id} ${name} > ~/.edit/farm/boat-machine.json`, 30);
    console.log("  Sign it in: open the address below, sign in, type the code, agree.");
    run(id, "~/.local/bin/edit login", 900);
    must(["stop", id], "boat stop");
    console.log(`  ${name} (${id}) is signed in and stopped.`);
  }
}

function switchTo(on: boolean): void {
  const file = join(HOME, "farm", "boat.json");
  let state: Record<string, unknown> = {};
  try {
    state = JSON.parse(fs.readFileSync(file, "utf8")) as Record<string, unknown>;
  } catch {
    // None yet.
  }
  fs.mkdirSync(join(HOME, "farm"), { recursive: true });
  fs.writeFileSync(file, `${JSON.stringify({ ...state, on }, null, 1)}\n`);
  console.log(on ? "This Mac's Edit drives the boat pool (from its next start)." : "This Mac's Edit no longer drives the boat pool.");
}

function status(): void {
  console.log(boat(["limits"]).out.trim());
  for (const one of pool()) console.log(`${one.name.padEnd(22)} ${one.id.padEnd(14)} ${one.state}`);
  try {
    console.log(fs.readFileSync(join(HOME, "farm", "boat.json"), "utf8").trim());
  } catch {
    console.log("This Mac doesn't drive the pool (bun scripts/boat-farm.ts on).");
  }
}

const [command, arg] = process.argv.slice(2);
try {
  if (!fs.existsSync(BOAT)) throw new Error(`no boat CLI at ${BOAT}`);
  if (command === "template") template();
  else if (command === "add") add(arg === undefined ? MOST : Math.max(1, Math.min(MOST, Number(arg) || 1)));
  else if (command === "on" || command === "off") switchTo(command === "on");
  else if (command === "status") status();
  else throw new Error("use: bun scripts/boat-farm.ts template | add [N] | on | off | status");
} catch (error) {
  console.error(`boat-farm: ${error instanceof Error ? error.message : String(error)}`);
  process.exit(1);
}
