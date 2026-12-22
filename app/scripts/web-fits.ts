// The oldest builds the website works with. edit.spheceo.com serves one UI to every computer, whichever build it's
// on, so a UI that needs a newer server would break work in progress on an older one. release.yml's `website` job
// (after every nightly and release, or on its own with `just deploy-web`) runs this first and builds the site with the
// answer: a computer before it is asked to update instead (apps/web/src/lib/devices.ts `tooOld`).
//
//   VITE_OLDEST="$(bun scripts/web-fits.ts)"     "151", or "160 0.0.2" once there are releases
//
// People on Stable only get releases, so the newest one must work with the site: until it does, the site stays as it
// is (nothing is printed), and a UI that needs more goes out with the next release. A nightly from before a newer
// release that fits is asked to update, as that release is what it's offered.
//
// It holds the web here against a build's own code:
// - its types: the web must still typecheck against the `@edit/types` that server was built with, so a
//   field it doesn't send, or sends in another shape, is found where it's read;
// - its routes: nothing the web calls may be missing there.
// When nothing out has what it needs, it fails and nothing is deployed: the change goes out with the next build.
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
  const own = /^\/api\/(?:account|devices|device-effects|window|work|host)(?:\/|$)/u;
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

/** Why the web here doesn't work with the server tagged `tag`; nothing when it does. */
function problemsWith(tag: string): string[] {
  if (git("tag", "--list", tag) === "") git("fetch", "--quiet", "origin", `refs/tags/${tag}:refs/tags/${tag}`);
  const then = routesOf(git("grep", "-h", "", tag, "--", "crates/edit-server/src/*.rs"));
  const now = routesOf(sources(join(APP, "crates/edit-server/src"), (name) => name.endsWith(".rs")).join("\n"));
  if (then.size < 100 || now.size < 100) throw new Error("The server's routes couldn't be read.");
  const web = sources(join(WEB, "src"), (name) => /\.tsx?$/u.test(name) && !/\.test\.|(?:^|\/)test\//u.test(name)).flatMap(addressesOf);
  return [...missingRoutes(web, now, then).map((route) => `calls ${route}, which it doesn't have`), ...typeProblems(tag)];
}

/** A build that's out: its tag, and when it was published. */
export interface Out {
  tag: string;
  at: string;
}

/**
 * The oldest of `builds` (oldest first) that fits, taking every one after a build that fits to fit too; `null` when the
 * newest doesn't. A look takes seconds, so the usual answer, the first, is tried before halving.
 */
export function oldestThatFits(builds: Out[], fits: (tag: string) => boolean): string | null {
  let high = builds.length - 1;
  if (high < 0 || !fits(builds[high]!.tag)) return null;
  if (high === 0 || fits(builds[0]!.tag)) return builds[0]!.tag;
  let low = 0;
  while (high - low > 1) {
    const middle = (low + high) >> 1;
    if (fits(builds[middle]!.tag)) high = middle;
    else low = middle;
  }
  return builds[high]!.tag;
}

const nightlyOf = (tag: string) => Number(/^nightly-(\d+)$/u.exec(tag)?.[1] ?? NaN);

/**
 * What the site is built with (`VITE_OLDEST`): the oldest nightly it works with, then the oldest release once there are
 * any. "held": people on Stable couldn't use it yet. "early": nobody could.
 */
export function oldestOf(nightlies: Out[], releases: Out[], fits: (tag: string) => boolean): string {
  const release = oldestThatFits(releases, fits);
  if (releases.length > 0 && release === null) return "held";
  const newest = nightlies.at(-1);
  const nightly = oldestThatFits(nightlies, fits);
  if (nightly !== null) return [nightlyOf(nightly), release?.slice(1)].filter((one) => one !== undefined).join(" ");
  // Every nightly is behind a release that fits: that's what they're offered.
  if (newest && release !== null && releases.at(-1)!.at > newest.at) return `${nightlyOf(newest.tag) + 1} ${release.slice(1)}`;
  return "early";
}

async function main() {
  const { OLDEST } = await import("../apps/web/src/lib/devices");
  // What's out, not what's tagged: a build whose Check failed has a tag and is on nobody's computer.
  const listed = JSON.parse(execFileSync("gh", ["release", "list", "--limit", "300", "--json", "tagName,isDraft,publishedAt"], { cwd: APP, encoding: "utf8" })) as { tagName: string; isDraft: boolean; publishedAt: string }[];
  const out = listed.filter((one) => !one.isDraft).map((one): Out => ({ tag: one.tagName, at: one.publishedAt })).sort((a, b) => a.at.localeCompare(b.at));
  const nightlies = out.filter((one) => nightlyOf(one.tag) >= OLDEST.nightly);
  const releases = out.filter((one) => /^v\d+\.\d+\.\d+$/u.test(one.tag) && one.tag !== "v0.0.0");
  const looked = new Map<string, boolean>();
  const oldest = oldestOf(nightlies, releases, (tag) => {
    const before = looked.get(tag);
    if (before !== undefined) return before;
    const problems = problemsWith(tag);
    console.error([problems.length === 0 ? `Works with ${tag}.` : `Doesn't work with ${tag}:`, ...problems.slice(0, 30).map((one) => "  " + one)].join("\n"));
    looked.set(tag, problems.length === 0);
    return problems.length === 0;
  });
  if (oldest === "held") return console.error(`The website stays as it is: people on Stable have ${releases.at(-1)!.tag}, which it wouldn't work with. It goes out with the next release.`);
  if (oldest === "early") {
    console.error("The website isn't deployed: no build out has what it needs. It goes out with the next one.");
    process.exit(1);
  }
  console.log(oldest);
}

if (process.argv[1]?.endsWith("web-fits.ts")) await main();
