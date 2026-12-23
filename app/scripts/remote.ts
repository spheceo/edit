// Reaching the team's computers directly through their Cloudflare Tunnels (the relay's /v1/devices/all), plus what
// they sent to the cloud (logs, reports, crashes), as the admin signed in to ~/.edit-dev (--home to change it). It runs
// the server program's `remote` command (crates/edit-server/src/remote_cli.rs, also `edit remote`): the built
// edit-server named by EDIT_SERVER, else this checkout's through cargo. Nothing of apps/server.
//
//   bun scripts/remote.ts devices                                 every computer: build, online, its address or why it cannot be reached
//   bun scripts/remote.ts latest [mac]                            offline latest report (works with the computer off)
//   bun scripts/remote.ts logs <mac> [since=2h] [grep=re] [level=warn|error] [area=x] [lines=500]
//   bun scripts/remote.ts crashes <mac> [days=7]                  macOS crash reports and unexpected stops
//   bun scripts/remote.ts reports [days]                          problem reports agents filed
//   bun scripts/remote.ts diagnostics <mac>                       live diagnostics over its tunnel
//   bun scripts/remote.ts live-logs <mac> [since=2h] [grep=re]    a live slice of its log over its tunnel
//   bun scripts/remote.ts call <mac> <METHOD> </api/…> [json]     any Edit route on it, over HTTPS
//   bun scripts/remote.ts unstick | restart [--now] [--hold …] | update [--now] [--hold …] | update-when-idle <mac>
//   bun scripts/remote.ts resume <mac> <id> | hold <mac> <kinds> | release <mac> | open <mac> | say <mac> <msg…>
//   bun scripts/remote.ts sh <mac> <command…> [--seconds 60]
//
//   --home DIR   the signed-in admin's Edit home (default ~/.edit-dev)
//   --dev        the dev relay (default: prod's)

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(import.meta.url);
const args = process.argv.slice(2);

if (args.length === 0 || args[0] === "help" || args[0] === "--help" || args[0] === "-h") {
  const lines = readFileSync(here, "utf8").split("\n");
  console.log(
    lines
      .filter((line) => line.startsWith("//"))
      .map((line) => line.slice(3))
      .join("\n"),
  );
  process.exit(0);
}

const app = join(dirname(here), "..");
const given = process.env.EDIT_SERVER;
const [program, before] =
  given !== undefined && given !== "" ? [given, ["remote"]] : ["cargo", ["run", "--quiet", "-p", "edit-server", "--", "remote"]];
const ran = spawnSync(program, [...before, ...args], { cwd: app, stdio: "inherit" });
if (ran.error !== undefined) {
  console.error(`remote: couldn't run ${program}: ${ran.error.message}`);
  process.exit(2);
}
process.exit(ran.status ?? 1);
