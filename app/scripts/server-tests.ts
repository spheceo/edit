// Link the server and engine once for all integration tests. Build a temporary Cargo test root from
// Cargo's own list of targets. Run each suite in its own process as usual (some have process-wide locks)
// with the same working directory, temporary homes, libtest defaults, watchdog and --no-fail-fast.
// cargo test --test <name> and just check-server tests keep using each file directly.
import { unlinkSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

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

async function compile() {
  writeFileSync(root, modules.join(""), { flag: "wx" });
  try {
    const targets = ["--test", "ci_suites", ...suites("edit-window").flatMap(t => ["--test", t.name])];
    const cargo = Bun.spawn([...process.argv.slice(2), ...targets, "--no-run", "--message-format=json-render-diagnostics"], {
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

function programs(output: string): Program[] {
  const tests: Program[] = [];
  for (const line of output.trim().split("\n")) {
    const message = JSON.parse(line);
    if (message.reason !== "compiler-artifact" || !message.profile.test || !message.executable) continue;
    tests.push({ name: message.target.name, cwd: dirname(message.manifest_path), path: message.executable });
  }
  if (!["edit-window", "edit-server", "ci_suites"].every(name => tests.some(test => test.name === name))) {
    throw new Error("Cargo did not build the server, window and integration test programs");
  }
  // Start the longer suites first. New tests need no entry here.
  const long = ["s5a", "p2_script_parity", "s6c", "subtitled", "s3b", "s5b", "s7a", "s6a5", "p1_host_issues", "s3a", "p3_footage_search", "s7b"];
  const priority = (name: string) => long.includes(name) ? long.indexOf(name) : long.length;
  return tests.flatMap(test => test.name === "ci_suites" ? split(test) : [test])
    .sort((a, b) => priority(a.name) - priority(b.name));
}

const pending = programs(await compile());
console.log(`Running ${pending.length} suites (${pending.reduce((n, t) => n + (t.cases?.length ?? 0), 0)} integration tests, plus the binaries' tests)`);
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
