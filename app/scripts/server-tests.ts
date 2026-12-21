// Link the server and engine once for all integration tests. Build a temporary Cargo test root from
// Cargo's own list of targets. Run each suite in its own process as usual (some have process-wide locks)
// with the same working directory, temporary homes, libtest defaults, watchdog and --no-fail-fast.
// On the Mac, --prepare runs the binary tests here and sends the integration test executable
// to the other runners. Each --shard selects its share from the same complete list of tests.
// cargo test --test <name> and just check-server tests keep using each file directly.
import { existsSync, mkdirSync, readFileSync, statSync, unlinkSync, utimesSync, writeFileSync } from "node:fs";
import { basename, dirname, resolve } from "node:path";

interface Program {
  name: string;
  cwd: string;
  path: string;
  cases?: string[];
}

interface Crate {
  name: string;
  targets: { name: string; kind: string[]; src_path: string }[];
}

const { packages }: { packages: Crate[] } = await Bun.$`cargo metadata --no-deps --format-version 1`.json();
function suites(crate: string) {
  return packages.find(pkg => pkg.name === crate)!.targets.filter(t => t.kind.includes("test"));
}
const server = suites("edit-server");
const root = "crates/edit-server/tests/ci_suites.rs";
const modules = server.map(t => {
  if (!/^[a-zA-Z_]\w*$/.test(t.name) || !t.src_path.endsWith(`/tests/${t.name}.rs`)) {
    throw new Error(`Unrecognised server test target: ${t.src_path}`);
  }
  return `#[path = "${t.name}.rs"]\nmod ${t.name};\n`;
});

async function compile(args: string[]) {
  const source = modules.join("");
  writeFileSync(root, source, { flag: "wx" });
  try {
    // Recreating an identical module list would make Cargo link the whole suite on every local
    // run. Keep only that generated file's timestamp. Cargo still tracks each test source itself.
    const previous = "target/ci_suites.rs";
    if (existsSync(previous) && readFileSync(previous, "utf8") === source) {
      const { mtime } = statSync(previous);
      utimesSync(root, mtime, mtime);
    } else {
      mkdirSync("target", { recursive: true });
      writeFileSync(previous, source);
    }
    const targets = ["--test", "ci_suites", ...suites("edit-window").flatMap(t => ["--test", t.name])];
    const cargo = Bun.spawn([...args, ...targets, "--no-run", "--message-format=json-render-diagnostics"], {
      stdout: "pipe", stderr: "inherit",
    });
    // A cancelled build must also remove the temporary target, or Cargo will discover it next time.
    const cancel = () => cargo.kill();
    process.once("SIGINT", cancel);
    process.once("SIGTERM", cancel);
    try {
      const output = await new Response(cargo.stdout).text();
      if (await cargo.exited !== 0) throw new Error("Could not build the server tests");
      return output;
    } finally {
      process.off("SIGINT", cancel);
      process.off("SIGTERM", cancel);
    }
  } finally {
    unlinkSync(root);
  }
}

// Build disjoint, exact filters from libtest's list. A missing suite or an unassigned case fails CI.
function split(program: Program): Program[] {
  const groups = new Map(server.map(t => [t.name, [] as string[]]));
  const list = Bun.spawnSync([program.path, "--list", "--format", "terse"], { cwd: program.cwd, stderr: "inherit" });
  if (!list.success) throw new Error("Could not list the integration tests");
  for (const line of list.stdout.toString().trim().split("\n")) {
    const match = /^(\w+)::.+: (?:test|benchmark)$/.exec(line);
    const cases = match && groups.get(match[1]!);
    if (!cases) throw new Error(`Unassigned test: ${line}`);
    cases.push(line.slice(0, line.lastIndexOf(": ")));
  }
  return Array.from(groups, ([name, cases]) => {
    if (!cases.length) throw new Error(`No tests collected for ${name}`);
    return { ...program, name, cases };
  });
}

// Keep the slower suites first. Ties (including new suites) have the same order on all Macs.
function ordered(tests: Program[]) {
  const long = [
    "s5a", "p2_script_parity", "s5b", "s6c", "subtitled", "s7a", "p3_footage_search", "s3a",
    "p1_host_issues", "s7b", "s3b", "s6b", "s6a5", "s8", "s6a4",
  ];
  const priority = (name: string) => long.includes(name) ? long.indexOf(name) : long.length;
  return tests.sort((a, b) => priority(a.name) - priority(b.name) || a.name.localeCompare(b.name, "en"));
}

async function programs(): Promise<Program[]> {
  const args = process.argv.slice(2);
  if (args[0] === "--shard") {
    const [, part, total, path] = args;
    const lane = Number(part) - 1;
    const count = Number(total);
    if (!path || args.length !== 4 || !Number.isInteger(lane) || !Number.isInteger(count) || lane < 0 || lane >= count) {
      throw new Error("Expected --shard <number> <total> <test program>");
    }
    const all = split({ name: "ci_suites", path: resolve(path), cwd: "crates/edit-server" });
    return ordered(all).flatMap((test, i) => {
      // The cloud tests share a lock within each process. Each Mac runs its share in its own process.
      if (test.name === "s5a") {
        const cases = test.cases!.sort().filter((_, j) => j % count === lane);
        return cases.length ? [{ ...test, cases }] : [];
      }
      return i % count === lane ? [test] : [];
    });
  }
  const prepare = args[0] === "--prepare";
  if (prepare) args.shift();
  const output = await compile(args);
  const tests: Program[] = [];
  for (const line of output.trim().split("\n")) {
    const message = JSON.parse(line);
    if (message.reason !== "compiler-artifact" || !message.profile.test || !message.executable) continue;
    tests.push({ name: message.target.name, cwd: dirname(message.manifest_path), path: message.executable });
  }
  if (!["edit-window", "edit-server", "ci_suites"].every(name => tests.some(test => test.name === name))) {
    throw new Error("Cargo did not build the server, window and integration test programs");
  }
  if (prepare) {
    // Keep the name Cargo gave it so the test watchdog recognises it on the other runners.
    const program = tests.find(test => test.name === "ci_suites")!;
    await Bun.$`zstd -q -f -1 ${program.path} -o target/${basename(program.path)}.zst`;
    return tests.filter(test => test !== program);
  }
  return ordered(tests.flatMap(test => test.name === "ci_suites" ? split(test) : [test]));
}

const pending = await programs();
if (!pending.length) throw new Error("No test programs selected");
console.log(`Running ${pending.length} suites (${pending.reduce((n, t) => n + (t.cases?.length ?? 0), 0)} integration tests)`);
const failed: string[] = [];
async function run() {
  for (let test = pending.shift(); test; test = pending.shift()) {
    const started = performance.now();
    console.log(`Starting ${test.name}`);
    const args = test.cases ? ["--exact", ...test.cases] : [];
    const proc = Bun.spawn([test.path, ...args], { cwd: test.cwd, stdout: "pipe", stderr: "inherit" });
    const log = await new Response(proc.stdout).text();
    const status = await proc.exited;
    console.log(`::group::${test.name} (${((performance.now() - started) / 1000).toFixed(1)} s)`);
    console.log(log);
    console.log("::endgroup::");
    if (status !== 0 || (test.cases && !log.includes(`running ${test.cases.length} test`))) {
      console.error(`::error::${test.name} failed (${proc.signalCode ?? status})`);
      failed.push(test.name);
    }
  }
}
await Promise.all([run(), run(), run()]);
if (failed.length) throw new Error(`Failed: ${failed.join(", ")}`);
