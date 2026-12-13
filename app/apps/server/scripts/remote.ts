// Reaching the team's computers directly through their Cloudflare Tunnels
// (tunnel.ts + relay /v1/devices/all), plus offline cloud logs/reports/crashes.
//
//   bun apps/server/scripts/remote.ts devices                                 all Macs: build, online, hostname
//   bun apps/server/scripts/remote.ts latest [mac]                            offline latest report (works with Mac off)
//   bun apps/server/scripts/remote.ts logs <mac> [since=2h] [grep=re] [level=warn|error] [area=x] [job=id] [lines=500]
//   bun apps/server/scripts/remote.ts crashes <mac> [days=7]                  macOS crash reports & unexpected stops
//   bun apps/server/scripts/remote.ts reports [days]                          agent-filed error reports
//   bun apps/server/scripts/remote.ts diagnostics <mac>                       live full diagnostics over tunnel
//   bun apps/server/scripts/remote.ts live-logs <mac> [since=2h] [grep=re]    live log slice over tunnel
//   bun apps/server/scripts/remote.ts call <mac> <METHOD> </api/…> [json]     direct HTTPS call to any Edit route
//   bun apps/server/scripts/remote.ts unstick | restart [--now] [--hold …] | update [--hold …] | update-when-idle <mac>
//   bun apps/server/scripts/remote.ts resume <mac> <id> | hold <mac> <kinds> | release <mac> | open <mac> | say <mac> <msg…>
//   bun apps/server/scripts/remote.ts sh <mac> <command…> [--seconds 60]

import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

const DEV_RELAY = "https://edit-relay-dev.sphe-g-personal.workers.dev";
if (process.argv.includes("--dev")) {
  process.argv.splice(process.argv.indexOf("--dev"), 1);
  process.env.EDIT_RELAY_URL = DEV_RELAY;
} else {
  delete process.env.EDIT_RELAY_URL;
}

await import("../src/cli.ts");
const accounts = await import("../src/accounts.ts");
const cloud = await import("../src/cloud.ts");
const problemReports = await import("../src/problem_reports.ts");
const relay = await import("../src/relay.ts");
const lastRun = await import("../src/last_run.ts");
const logShip = await import("../src/log_ship.ts");
const logRead = await import("../src/log_read.ts");

const OUT = path.join(os.tmpdir(), "edit-remote");
fs.mkdirSync(OUT, { recursive: true });

const argv = process.argv.slice(2);
const flag = (name: string, fallback: string) => {
  const at = argv.indexOf(name);
  if (at < 0) return fallback;
  const value = argv[at + 1] ?? fallback;
  argv.splice(at, 2);
  return value;
};
const home = flag("--home", path.join(os.homedir(), ".edit-dev"));
const holdFlag = flag("--hold", "");
const shSeconds = Number(flag("--seconds", "60"));
const nowFlag = argv.includes("--now");
if (nowFlag) argv.splice(argv.indexOf("--now"), 1);
const [command = "help", ...rest] = argv;

function fail(message: string): never {
  console.error(`remote: ${message}`);
  process.exit(2);
}

if ((command === "help" && rest.length === 0) || command === "--help") {
  console.log(fs.readFileSync(import.meta.path, "utf8").split("\n").filter((line) => line.startsWith("//")).map((line) => line.slice(3)).join("\n"));
  process.exit(0);
}

await accounts.renew(home);
const status = accounts.status() as { signed_in?: boolean; admin?: boolean; person?: { email?: string } | null };
if (status.signed_in !== true) fail(`nobody is signed in to ${home}: sign in to Edit there (or give --home)`);
if (status.admin !== true) fail(`${status.person?.email ?? "this sign-in"} isn't an admin`);
const token = accounts.accessToken();
if (!token) fail("no access token after renew");

interface TunnelDevice {
  machine: string;
  name: string;
  hostname: string;
  persistent: boolean;
  build: string | null;
  online: boolean | null;
  seenAt: number;
  email?: string | null;
}

const slug = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 40) || "mac";
const ago = (iso: string | number) => {
  const ms = Date.now() - (typeof iso === "number" ? iso : Date.parse(iso));
  if (!Number.isFinite(ms)) return "never";
  return ms < 3_600_000 ? `${Math.round(ms / 60_000)} min ago` : ms < 172_800_000 ? `${(ms / 3_600_000).toFixed(1)} h ago` : `${Math.round(ms / 86_400_000)} days ago`;
};

function parseOpts(words: string[]): Map<string, string> {
  const out = new Map<string, string>();
  for (const word of words) {
    const eq = word.indexOf("=");
    if (eq > 0) out.set(word.slice(0, eq), word.slice(eq + 1));
  }
  return out;
}

async function devices(): Promise<TunnelDevice[]> {
  const res = await fetch(`${relay.url()}/v1/devices/all`, { headers: { authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(20_000) });
  if (!res.ok) fail(`/v1/devices/all answered ${res.status}: ${await res.text()}`);
  const data = (await res.json()) as { devices: TunnelDevice[] };
  return data.devices ?? [];
}

async function find(name: string | undefined): Promise<TunnelDevice> {
  if (name === undefined) fail("name a Mac (devices lists them)");
  const all = await devices();
  const wanted = name.toLowerCase();
  const exact = all.filter((one) => one.machine === name || slug(one.name) === slug(name));
  const found = exact.length > 0 ? exact : all.filter((one) => one.name.toLowerCase().includes(wanted) || (one.email ?? "").toLowerCase().includes(wanted) || one.machine.startsWith(name));
  if (found.length === 0) fail(`no Mac matches "${name}": ${all.map((one) => one.name).join(", ") || "none"}`);
  if (found.length > 1) fail(`"${name}" matches multiple Macs: ${found.map((one) => `${one.name} (${one.email ?? one.machine})`).join(", ")}`);
  return found[0]!;
}

async function tunnelFetch(device: TunnelDevice, route: string, init: RequestInit = {}): Promise<Response> {
  const url = `https://${device.hostname}${route.startsWith("/") ? route : `/${route}`}`;
  const res = await fetch(url, {
    ...init,
    headers: { authorization: `Bearer ${token}`, ...(init.headers ?? {}) },
    signal: AbortSignal.timeout(Math.max(30_000, (shSeconds + 15) * 1000)),
  });
  if (!res.ok) fail(`${device.name} (${url}) answered ${res.status}: ${await res.text()}`);
  return res;
}

async function latestReports(): Promise<Map<string, { from: string; sent: string; path: string }>> {
  const out = new Map<string, { from: string; sent: string; path: string }>();
  for (const one of await problemReports.latest(path.join(OUT, "home"))) out.set(slug(one.mac), { from: one.from, sent: one.sent, path: one.path });
  return out;
}

async function sentFrom(name: string | undefined): Promise<string> {
  if (name === undefined) fail("name a Mac (latest lists them)");
  const macs = (await cloud.list("edit/reports/latest/")).map((one) => one.key.slice("edit/reports/latest/".length).replace(/\.txt$/u, ""));
  const wanted = slug(name);
  const found = macs.includes(wanted) ? [wanted] : macs.filter((mac) => mac.includes(wanted));
  if (found.length > 1) fail(`${name} could be ${found.join(" or ")}`);
  return found[0] ?? wanted;
}

try {
  switch (command) {
    case "devices": {
      const [list, reports] = await Promise.all([devices(), latestReports()]);
      for (const one of list) {
        const report = reports.get(slug(one.name));
        const state = one.online === true ? "online " : one.online === false ? "offline" : "unknown";
        console.log(`${one.name.padEnd(28)} ${state}  ${(one.build ?? "-").padEnd(10)} seen ${ago(one.seenAt).padEnd(11)} ${one.hostname}${one.email ? `  (${one.email})` : ""}${report ? `  report ${ago(report.sent)}` : ""}`);
      }
      break;
    }
    case "latest": {
      const reports = await latestReports();
      if (rest[0] === undefined) {
        for (const [mac, one] of reports) {
          const lines = fs.readFileSync(one.path, "utf8").split("\n");
          const attention = lines.slice(lines.indexOf("Needs attention:") + 1, lines.indexOf("Machine:")).filter((line) => line.trim() !== "");
          console.log(`${mac} · ${one.from} · ${ago(one.sent)}\n  ${attention.join("\n  ")}`);
        }
      } else {
        const one = [...reports].find(([mac]) => mac.includes(slug(rest[0]!)));
        if (one === undefined) fail(`no latest report from ${rest[0]}: ${[...reports.keys()].join(", ")}`);
        console.log(`(sent ${ago(one[1].sent)}, ${one[1].sent})\n`);
        console.log(fs.readFileSync(one[1].path, "utf8"));
      }
      break;
    }
    case "diagnostics": {
      const device = await find(rest[0]);
      const text = await (await tunnelFetch(device, "/remote/diagnostics")).text();
      const kept = path.join(OUT, `${slug(device.name)}-${Date.now()}.txt`);
      fs.writeFileSync(kept, text);
      console.log(text);
      console.error(`remote: kept in ${kept}`);
      break;
    }
    case "live-logs": {
      const device = await find(rest[0]);
      const opts = parseOpts(rest.slice(1));
      const params = new URLSearchParams();
      for (const [k, v] of opts) params.set(k, v);
      const data = (await (await tunnelFetch(device, `/remote/logs?${params}`)).json()) as { matched: number; lines: string[] };
      console.log(data.lines.join("\n"));
      console.error(`remote: ${data.matched} matched (${data.lines.length} shown)`);
      break;
    }
    case "call": {
      const device = await find(rest[0]);
      const [method, route, body] = rest.slice(1);
      if (!method || !route) fail("call <mac> <METHOD> </api/…> [json]");
      const res = await tunnelFetch(device, route, {
        method: method.toUpperCase(),
        ...(body === undefined ? {} : { headers: { "content-type": "application/json" }, body }),
      });
      console.log(await res.text());
      break;
    }
    case "unstick":
    case "restart":
    case "update":
    case "update-when-idle":
    case "resume":
    case "hold":
    case "release":
    case "open":
    case "say":
    case "sh": {
      const device = await find(rest[0]);
      const words = rest.slice(1);
      const payload: Record<string, unknown> = { do: command };
      if (command === "resume") payload.project = words[0];
      else if (command === "hold") payload.what = words;
      else if (command === "say") payload.message = words.join(" ");
      else if (command === "sh") Object.assign(payload, { command: words.join(" "), seconds: shSeconds });
      else if (command === "restart" || command === "update") {
        if (nowFlag) payload.now = true;
        if (holdFlag !== "") payload.hold = holdFlag.split(",");
      }
      const res = await tunnelFetch(device, "/remote/admin", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(payload) });
      const data = (await res.json()) as { detail?: string; output?: string; code?: number };
      if (data.output !== undefined) console.log(data.output);
      else console.log(data.detail ?? JSON.stringify(data));
      break;
    }
    case "logs": {
      const mac = await sentFrom(rest[0]);
      const options = parseOpts(rest.slice(1));
      const job = options.get("job");
      const since = logRead.duration(options.get("since") ?? (job === undefined ? "2h" : "30d"));
      if (since === null) fail(`since=${options.get("since")} isn't a time: 30m, 2h, 1d`);
      const picked = await logRead.logs(home, {
        from: Date.now() - since,
        mac,
        limit: Math.max(Number(options.get("lines") ?? 500) || 500, 1),
        ...Object.fromEntries(["level", "area", "grep", "job"].flatMap((name) => (options.get(name) === undefined ? [] : [[name, options.get(name)!]]))),
      });
      for (const note of picked.notes) console.error(`remote: ${note}`);
      const kept = path.join(OUT, `${mac}-log-${Date.now()}.log`);
      fs.writeFileSync(kept, `${picked.lines.join("\n")}\n`);
      console.log(picked.lines.join("\n"));
      console.error(`remote: ${picked.matched} line(s) matched${picked.job === null ? "" : ` (job ${picked.job.id})`}; kept in ${kept}`);
      break;
    }
    case "crashes": {
      const mac = await sentFrom(rest[0]);
      const days = Number(parseOpts(rest.slice(1)).get("days") ?? 7);
      const paths = await logShip.pullCrashes(mac, Number.isFinite(days) && days > 0 ? days : 7, path.join(OUT, "crashes", mac));
      if (paths.length === 0) console.log(`no crash or unexpected stop from ${mac} in ${days} days`);
      for (const file of paths) {
        const sent = logShip.readSent(file);
        const plain = file.replace(/\.gz$/u, "");
        fs.writeFileSync(plain, `${sent.lines.join("\n")}\n`);
        const body = file.endsWith(".ips.gz") ? (lastRun.crashSummary(sent.lines.join("\n")) ?? "a crash report this can't read") : sent.lines.join("\n");
        console.log(`== ${new Date(logShip.keyTime(file) ?? 0).toISOString()} · ${path.basename(plain)} (${plain})\n${body}\n`);
      }
      break;
    }
    case "reports": {
      for (const one of await problemReports.pull(path.join(OUT, "home"), Number(rest[0] ?? 7))) console.log(`${one.sent} · ${one.mac} · ${one.from}\n  ${one.summary}\n  ${one.path}`);
      break;
    }
    default:
      fail(`unknown command ${command}: bun apps/server/scripts/remote.ts help`);
  }
} catch (error) {
  fail(error instanceof Error ? error.message : String(error));
}
process.exit(0);
