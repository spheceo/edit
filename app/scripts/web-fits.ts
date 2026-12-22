// Whether the website works with the Edit already on the team's computers. edit.spheceo.com serves one
// UI to every computer, whichever nightly it's on, so a deploy that needs a newer server breaks work in
// progress. `just deploy-web` runs this first and stops on any answer but yes.
//
//   bun scripts/web-fits.ts
//
// The site opens a computer from nightly OLDEST on (apps/web/src/lib/devices.ts), and says "Update Edit"
// for one before it. So this holds the web here against that nightly's own code:
// - its types: the web must still typecheck against the `@edit/types` that server was built with, so a
//   field it doesn't send, or sends in another shape, is found where it's read;
// - its routes: nothing the web calls may be missing there.
// When it doesn't fit, a nightly goes out with the change first; then OLDEST becomes that nightly.
//
// It can't see a route that behaves differently with the same types.

import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const APP = join(import.meta.dirname, "..");
const WEB = join(APP, "apps/web");
const HOLE = "\0";

const git = (...args: string[]) => execFileSync("git", args, { cwd: APP, encoding: "utf8", maxBuffer: 256 * 1024 * 1024 });

/** Every "METHOD /path" a server's source answers. */
export function routesOf(source: string): Set<string> {
  const found = new Set<string>();
  for (const at of source.matchAll(/\.route\(\s*"([^"]+)"/gu)) {
    let depth = 1;
    let end = at.index + at[0].length;
    for (; end < source.length && depth > 0; end++) depth += source[end] === "(" ? 1 : source[end] === ")" ? -1 : 0;
    for (const [, method] of source.slice(at.index + at[0].length, end).matchAll(/\b(get|post|put|patch|delete|any)\(/gu)) found.add(`${method!.toUpperCase()} ${at[1]}`);
  }
  return found;
}

/** Every address written in the web's source, `HOLE` where a value goes in. */
export function addressesOf(source: string): string[] {
  const holed = source.replace(/\$\{(?:[^{}]|\{[^{}]*\})*\}/gu, HOLE);
  return [...holed.matchAll(/[`"]([^`"\s]*\/[^`"\s]*)[`"]/gu)].map((one) => one[1]!.split("?")[0]!);
}

/** Whether `address` calls the route at `path`: word for word, its values where the route takes one. */
export function calls(address: string, path: string): boolean {
  let asked = address.split("/");
  let answered = path.split("/");
  // `${base(id)}/share`: whatever comes before.
  if (asked[0] === HOLE) {
    asked = asked.slice(1);
    answered = answered.slice(-asked.length);
  } else if (!address.startsWith("/")) return false;
  if (asked.length !== answered.length || !asked.some((part) => part !== "" && !part.includes(HOLE))) return false;
  return answered.every((part, at) => (part.startsWith("{") ? asked[at] === "" || asked[at]!.includes(HOLE) : part === asked[at]));
}

/** The routes `web` calls that `now` answers and `then` doesn't. The site's Worker answers a few itself. */
export function missingRoutes(web: string[], now: Set<string>, then: Set<string>): string[] {
  const own = /^\/api\/(?:account|devices|device-effects|window|update|host)(?:\/|$)/u;
  return [...now].filter((route) => {
    const path = route.slice(route.indexOf(" ") + 1);
    return !then.has(route) && !own.test(path) && web.some((address) => calls(address, path));
  });
}

/**
 * What TypeScript said that's about the server. A constant or function in `@edit/types` the nightly hadn't yet goes
 * out inside the web itself, so its absence there is nothing; an untyped value only follows from another line.
 */
export function aboutServer(said: string, types: string): string[] {
  return said.split("\n").filter((line) => {
    if (!/error TS\d+/u.test(line) || /error TS70(?:06|31)/u.test(line)) return false;
    const missing = /error TS2305: .* has no exported member '(\w+)'/u.exec(line)?.[1];
    return missing === undefined || !new RegExp(`export (?:async )?(?:const|function|class) ${missing}\\b`, "u").test(types);
  });
}

function sources(dir: string, wanted: (name: string) => boolean): string[] {
  return readdirSync(dir, { recursive: true, encoding: "utf8" }).filter(wanted).map((name) => readFileSync(join(dir, name), "utf8"));
}

function typeProblems(tag: string): string[] {
  const dir = mkdtempSync(join(tmpdir(), "edit-web-fits-"));
  const config = join(WEB, "tsconfig.fits.json");
  try {
    const types = join(dir, "types");
    mkdirSync(types);
    execFileSync("tar", ["-x", "-C", types], { input: execFileSync("git", ["archive", `${tag}:app/packages/edit-types/src`], { cwd: join(APP, ".."), maxBuffer: 256 * 1024 * 1024 }) });
    writeFileSync(config, JSON.stringify({
      extends: "./tsconfig.json",
      compilerOptions: { paths: { "@edit/types": [join(types, "index.ts")], "@edit/types/*": [join(types, "*")] } },
      exclude: ["**/*.test.ts", "**/*.test.tsx", "src/**/test/**"],
    }));
    const ran = spawnSync(join(WEB, "node_modules/.bin/tsc"), ["-p", config], { cwd: WEB, encoding: "utf8" });
    if (ran.error) throw ran.error;
    if (ran.status !== 0 && !/error TS\d+/u.test(ran.stdout)) throw new Error(ran.stdout + ran.stderr);
    return aboutServer(ran.stdout, sources(join(APP, "packages/edit-types/src"), (name) => name.endsWith(".ts")).join("\n"));
  } finally {
    rmSync(config, { force: true });
    rmSync(dir, { recursive: true, force: true });
  }
}

/** Why the web here doesn't work with nightly `number`'s server; nothing when it does. */
function problemsWith(number: number): string[] {
  const tag = `nightly-${number}`;
  if (git("tag", "--list", tag) === "") git("fetch", "--quiet", "origin", `refs/tags/${tag}:refs/tags/${tag}`);
  const then = routesOf(git("grep", "-h", "", tag, "--", "crates/edit-server/src/*.rs"));
  const now = routesOf(sources(join(APP, "crates/edit-server/src"), (name) => name.endsWith(".rs")).join("\n"));
  if (then.size < 100 || now.size < 100) throw new Error("The server's routes couldn't be read.");
  const web = sources(join(WEB, "src"), (name) => /\.tsx?$/u.test(name) && !/\.test\.|(?:^|\/)test\//u.test(name)).flatMap(addressesOf);
  return [...missingRoutes(web, now, then).map((route) => `calls ${route}, which it doesn't have`), ...typeProblems(tag)];
}

async function main() {
  const { OLDEST } = await import("../apps/web/src/lib/devices");
  const newest = Math.max(0, ...[...git("ls-remote", "--tags", "origin", "nightly-*").matchAll(/refs\/tags\/nightly-(\d+)$/gmu)].map((one) => Number(one[1])));
  const stop = (why: string): never => {
    console.error(why);
    process.exit(1);
  };
  if (newest < OLDEST) stop(`Not deployed: the website needs nightly-${OLDEST} on people's computers, and the latest out is nightly-${newest}.`);
  const problems = problemsWith(OLDEST);
  if (problems.length === 0) return console.log(`The website works with nightly-${OLDEST} and later (the latest is nightly-${newest}).`);
  const fits = newest > OLDEST && problemsWith(newest).length === 0;
  stop([
    `Not deployed: this would break the website for a computer on nightly-${OLDEST}.`,
    ...problems.slice(0, 30).map((one) => "  " + one),
    fits
      ? `It works with nightly-${newest}: set OLDEST to ${newest} in apps/web/src/lib/devices.ts once the team has it, and older computers are asked to update.`
      : "No nightly out has what it needs: make one first, then set OLDEST in apps/web/src/lib/devices.ts to it.",
  ].join("\n"));
}

if (process.argv[1]?.endsWith("web-fits.ts")) await main();
