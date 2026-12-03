// The farm's boat.dev cluster, set up by hand once (apps/server/src/farm/boat.ts runs it after: why it's one machine
// with one sign-in, and how it scales, is at its top).
//
//   bun scripts/boat-farm.ts setup        the cluster: its boat environment, the worker snapshot (Linux Edit, never
//                                         signed in), and the head (Linux Edit signed in once by device code, a boat
//                                         API key limited to the cluster's environment), left stopped
//   bun scripts/boat-farm.ts on | off     this Mac wakes the head when chunks wait (its installed Edit, ~/.edit/farm/boat.json)
//   bun scripts/boat-farm.ts status       the cluster, boat's limits, what the provider knows
//
// Once boat's plan is paid (boat billing → the $20/month plan; nothing here works before: boat answers 402
// subscription_required), Sphe runs, from app/ on his Mac, with mamagi's Convex deployed from the accounts branch
// that knows `slots` (a head's heartbeat is refused before it):
//   1. `~/.ascii/bin/boat limits --all`: canStart true, `large` available, 12 starts a minute.
//   2. `bun scripts/boat-farm.ts setup` (about 15 minutes; prints each step). Once, it prints a code: open
//      accounts.spheceo.com/device, sign in as yourself (the cluster is the admin's machine), type the code, agree.
//      That's the only sign-in: the head is one device there and one machine on the farm (`edit machines`: kind boat).
//   3. `bun scripts/boat-farm.ts on`, then restart the installed Edit (or wait for the next nightly) so its server
//      starts the provider.
//   4. Try it: an export while every Mac is busy: `status` shows the head woken, `edit machines` the cluster with its
//      slots, `edit tasks` its chunks on it (several at once), `boat list` its workers coming and going; five minutes
//      after the queue empties every worker is deleted and the head stopped. `boat list` must show nothing running
//      after that (boat stops any VM by itself an hour after its last extension anyway).
//   5. Kick it (`edit machine edit-farm kick`): the head stops claiming at once, its workers go, and the provider
//      deletes every VM of it. `setup` makes it again.
//   6. Check the bill a day later (`boat usage <id>`), and that the bench sandbox bx_rv382w22 is untouched.
// Tested with the CLI mocked only (test/boat.test.ts); unproven against boat itself: an env-scoped API key forking
// (`boat api-key create --env`, else a full-sandbox key on the head), `boat` on the head's PATH, `--network allow`
// reaching R2, and `boat push` of the head's Edit onto an older worker.
// The head updates itself on each wake (farm/boat.ts `AFTER_RESUME`); a worker on an older build is brought to the
// head's and the snapshot saved again from it. `setup` again (after `boat delete` of the head) when the base system
// needs to change.

import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";

const BOAT = join(homedir(), ".ascii", "bin", "boat");
const HEAD = "edit-farm-head";
const WORKER_SNAPSHOT = "edit-farm-worker";
const ENV = "edit-farm";
const HOME = join(homedir(), ".edit");

/** What every cluster VM installs: Mesa's CPU drivers (wgpu draws on llvmpipe/lavapipe), then Edit's newest nightly. */
const BASE = [
  "set -eu",
  "sudo apt-get update -qq",
  "sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq curl ca-certificates mesa-vulkan-drivers libvulkan1 libgl1-mesa-dri libegl1 fonts-liberation",
  "curl -fsSL https://raw.githubusercontent.com/spheceo/edit/main/install.sh | EDIT_VERSION=nightly sh",
  "~/.local/bin/edit --version",
];
/** A worker: nothing else, and nothing of Edit's data (no sign-in, no secrets). */
const WORKER_SETUP = [...BASE, "rm -rf ~/.edit"].join(" && ");
/** The head: Chrome too (it renders a chunk itself when boat won't start a worker; Linux Edit draws effects in it), and Edit as a login service. */
const HEAD_SETUP = [
  ...BASE.slice(0, 3),
  "curl -fsSL -o /tmp/chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb",
  "sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq /tmp/chrome.deb && rm -f /tmp/chrome.deb",
  ...BASE.slice(3),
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

function cluster(): { id: string; name: string; state: string }[] {
  const value = must(["list", "--all"], "boat list");
  return (Array.isArray(value.sandboxes) ? (value.sandboxes as { id: string; name: string; state: string }[]) : []).filter((one) => one.name === HEAD || one.name?.startsWith("edit-farm-"));
}

const idOf = (value: Record<string, unknown>): string => {
  const id = typeof value.id === "string" ? value.id : JSON.stringify(value).match(/"(bx_[a-z0-9]+)"/)?.[1];
  if (id === undefined) throw new Error(`boat didn't say the new sandbox's id: ${JSON.stringify(value).slice(0, 200)}`);
  return id;
};

/** The cluster's boat environment (an empty one: nothing of the account's goes into its VMs), made once; its id. */
function environment(): string {
  if (boat(["env", "info", ENV, "--json"]).code !== 0) must(["env", "new", ENV], "boat env new");
  const info = must(["env", "info", ENV], "boat env info");
  const id = typeof info.id === "string" ? info.id : typeof (info.environment as { id?: unknown } | undefined)?.id === "string" ? String((info.environment as { id: string }).id) : null;
  if (id === null) throw new Error(`boat didn't say ${ENV}'s id: ${JSON.stringify(info).slice(0, 200)}`);
  return id;
}

function setup(): void {
  if (cluster().some((one) => one.name === HEAD)) throw new Error(`${HEAD} is there already: delete it first (boat delete <id> --yes)`);
  const env = environment();
  const flags = ["--environment", ENV, "--no-env", "--no-monitoring", "--inbound", "boat-only"];

  console.log(`\n1. The worker snapshot ${WORKER_SNAPSHOT}: Linux Edit, never signed in.`);
  const base = idOf(must(["new", "--type", "large", "--name", "edit-farm-worker-base", ...flags, "--no-auto-stop"], "boat new"));
  run(base, WORKER_SETUP);
  must(["stop", base], "boat stop");
  must(["snapshot", base, WORKER_SNAPSHOT], "boat snapshot");
  must(["delete", base, "--yes"], "boat delete");

  console.log(`\n2. The head ${HEAD}: the cluster's one sign-in.`);
  // Its boat key, limited to the cluster's environment (forking its workers, stopping itself), reaches it as a file
  // written before it starts: never on a command line.
  const key = must(["api-key", "create", HEAD, "--env", env, "--preset", "full-sandbox", "--ttl", "365d"], "boat api-key create");
  const secret = [key.secret, key.key, key.token].find((one): one is string => typeof one === "string");
  if (secret === undefined) throw new Error("boat didn't show the new key's secret");
  const keyFile = join(fs.mkdtempSync(join(tmpdir(), "edit-farm-")), "key");
  fs.writeFileSync(keyFile, secret, { mode: 0o600 });
  let head: string;
  try {
    head = idOf(must(["new", "--type", "default", "--name", HEAD, ...flags, "--ttl", "3600", "--file", `.config/edit-farm/boat-key=${keyFile}`], "boat new"));
  } finally {
    fs.rmSync(keyFile, { force: true });
  }
  run(head, HEAD_SETUP);
  run(head, "boat login --key-stdin < ~/.config/edit-farm/boat-key && rm -f ~/.config/edit-farm/boat-key", 60);
  // Its own machine id (Edit names a machine by it: machine.ts), and which sandbox it is (farm/boat.ts `boatHere`).
  run(head, "sudo rm -f /etc/machine-id && sudo systemd-machine-id-setup >/dev/null", 60);
  run(head, `mkdir -p ~/.edit/farm && printf '{"sandbox":"%s","name":"edit-farm"}\\n' ${head} > ~/.edit/farm/boat-machine.json`, 30);
  console.log("  Sign it in: open the address below, sign in, type the code, agree. This is the cluster's only sign-in.");
  run(head, "~/.local/bin/edit login", 900);
  must(["stop", head], "boat stop");
  console.log(`\nThe cluster is set up and stopped (head ${head}). Next: bun scripts/boat-farm.ts on`);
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
  console.log(on ? "This Mac's Edit wakes the boat cluster (from its next start)." : "This Mac's Edit no longer wakes the boat cluster.");
}

function status(): void {
  console.log(boat(["limits"]).out.trim());
  for (const one of cluster()) console.log(`${one.name.padEnd(28)} ${one.id.padEnd(14)} ${one.state}`);
  try {
    console.log(fs.readFileSync(join(HOME, "farm", "boat.json"), "utf8").trim());
  } catch {
    console.log("This Mac doesn't wake the cluster (bun scripts/boat-farm.ts on).");
  }
}

const [command] = process.argv.slice(2);
try {
  if (!fs.existsSync(BOAT)) throw new Error(`no boat CLI at ${BOAT}`);
  if (command === "setup") setup();
  else if (command === "on" || command === "off") switchTo(command === "on");
  else if (command === "status") status();
  else throw new Error("use: bun scripts/boat-farm.ts setup | on | off | status");
} catch (error) {
  console.error(`boat-farm: ${error instanceof Error ? error.message : String(error)}`);
  process.exit(1);
}
