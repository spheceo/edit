// CI runs the very same executables as "just check-server tests". Cargo builds them together but normally
// waits for each to exit before starting the next. Run a few alongside one another, each in its crate as
// Cargo does. They use ephemeral ports and temporary homes. Keep one process per suite (some tests share
// process-wide locks), the normal libtest defaults, the watchdog in watch-tests.sh and --no-fail-fast.
import { dirname } from "node:path";

interface Program {
  name: string;
  cwd: string;
  path: string;
}

function programs(output: string): Program[] {
  const tests: Program[] = [];
  for (const line of output.trim().split("\n")) {
    const message = JSON.parse(line);
    if (message.reason !== "compiler-artifact" || !message.profile.test || !message.executable) continue;
    tests.push({ name: message.target.name, cwd: dirname(message.manifest_path), path: message.executable });
  }
  if (!tests.some((test) => test.name === "edit-window") || !tests.some((test) => test.name === "edit-server") || tests.length < 3) {
    throw new Error("Cargo did not build the server, window and integration test programs");
  }
  // Start the longer suites first. New tests need no entry here.
  const long = ["s5a", "p2_script_parity", "s6c", "s7a", "s5b"];
  const priority = (name: string) => long.includes(name) ? long.indexOf(name) : long.length;
  return tests.sort((a, b) => priority(a.name) - priority(b.name));
}

const cargo = Bun.spawn([...process.argv.slice(2), "--no-run", "--message-format=json-render-diagnostics"], {
  stdout: "pipe", stderr: "inherit",
});
const output = await new Response(cargo.stdout).text();
if (await cargo.exited !== 0) process.exit(1);
const pending = programs(output);
console.log(`Running ${pending.length} test programs`);
const failed: string[] = [];
async function run() {
  for (let test = pending.shift(); test; test = pending.shift()) {
    const started = performance.now();
    console.log(`Starting ${test.name}`);
    const proc = Bun.spawn(test.name === "s5a" ? [test.path, "--show-output"] : [test.path], { cwd: test.cwd, stdout: "pipe", stderr: "inherit" });
    const log = await new Response(proc.stdout).text();
    const status = await proc.exited;
    console.log(`::group::${test.name} (${((performance.now() - started) / 1000).toFixed(1)} s)`);
    console.log(log);
    console.log("::endgroup::");
    if (status !== 0) {
      console.error(`::error::${test.name} failed (${proc.signalCode ?? status})`);
      failed.push(test.name);
    }
  }
}
await Promise.all([run(), run(), run()]);
if (failed.length) throw new Error(`Failed: ${failed.join(", ")}`);
