// `edit timeline`, `edit timings` and `edit logs`'s picks, from a data folder's files with no Edit running.

import { expect, test } from "bun:test";
import * as fs from "node:fs";
import * as nodePath from "node:path";

import * as diag from "../src/diag.ts";
import { scratch } from "./helpers/home.ts";
import { fixture } from "./helpers/trace_fixture.ts";

const MAIN = nodePath.join(import.meta.dir, "../src/main.ts");

function edit(args: string[]) {
  const { FORCE_COLOR: _forced, EDIT_HOME: _home, ...plain } = process.env;
  // A port nothing serves: read from the files alone. The log's times are read in this test's time zone (bun test's own).
  const run = Bun.spawnSync([process.execPath, MAIN, ...args, "--port", "1"], { stdin: "ignore", stdout: "pipe", stderr: "pipe", env: { ...plain, NO_COLOR: "1", TZ: Intl.DateTimeFormat().resolvedOptions().timeZone } });
  return { code: run.exitCode, stdout: run.stdout.toString(), stderr: run.stderr.toString() };
}

test("edit timeline, timings and logs --job read a data folder's files with no Edit running", () => {
  const { dir, cleanup } = scratch("cli-trace");
  try {
    const logs = nodePath.join(dir, "logs");
    fs.mkdirSync(logs, { recursive: true });
    const spans = fixture();
    fs.writeFileSync(nodePath.join(logs, "timings.jsonl"), `${spans.map((span) => JSON.stringify(span)).join("\n")}\n`);
    const at = spans.find((span) => span.id === span.job)!.start;
    fs.writeFileSync(
      nodePath.join(logs, "edit.log"),
      [
        `${diag.stamp(at - 3_600_000)} INFO [export] Boyfriends exported an hour before`,
        `${diag.stamp(at + 1000)} INFO [export] Boyfriends: 0 of 6 chunks already made`,
        `${diag.stamp(at + 2000)} INFO [cloud] uploaded something else`,
        `${diag.stamp(at + 191_000)} WARN [export] export-k2m9qa (Boyfriends) · join failed after 9.1 s: joined 33826 frames, not 33786`,
        "  a continuation line",
        `${diag.stamp(at + 252_000)} INFO [export] export export-k2m9qa (Boyfriends) done in 4 min 12 s`,
      ].join("\n") + "\n",
    );
    const timeline = edit(["timeline", "k2m9qa", "--home", dir]);
    expect(timeline.code).toBe(0);
    expect(timeline.stdout).toContain("export export-k2m9qa · Boyfriends (p1794436996566-38)");
    expect(timeline.stdout).toContain("FAILED: joined 33826 frames");
    expect(JSON.parse(edit(["timeline", "export:p1794436996566-38", "--home", dir, "--json"]).stdout).job.id).toBe("export-k2m9qa");
    expect(edit(["timeline", "nothing-like-it", "--home", dir]).stderr).toContain("no job nothing-like-it in the timings here");
    const timings = edit(["timings", "--since", "3650d", "--category", "export", "--home", dir]);
    expect(timings.code).toBe(0);
    expect(timings.stdout).toContain("export: 1 · typical 4 min 12 s");
    expect(timings.stdout).toMatch(/6\s+18\.0s\s+20\.0s\s+20\.0s\s+1m45s\s+3%\s+export: chunk/u);
    expect(JSON.parse(edit(["timings", "--since", "3650d", "--name", "join", "--home", dir, "--json"]).stdout).stages.map((one: { name: string }) => one.name)).toEqual(["join"]);
    // The job's lines while it ran, by its id or project's name; not the one an hour before, nor another area's.
    const job = edit(["logs", "--job", "k2m9qa", "--home", dir]);
    expect(job.stdout.trim().split("\n")).toEqual([
      expect.stringContaining("0 of 6 chunks already made"),
      expect.stringContaining("join failed after 9.1 s"),
      "  a continuation line",
      expect.stringContaining("done in 4 min 12 s"),
    ]);
    expect(job.stderr).toContain("3 lines matched · job export-k2m9qa");
    const warned = edit(["logs", "--level", "warn", "--since", "3650d", "--json", "--home", dir]);
    expect(warned.stdout.trim().split("\n").map((line) => JSON.parse(line) as { at: string; level: string; area: string; message: string })).toEqual([
      { at: diag.stamp(at + 191_000), level: "warn", area: "export", message: "export-k2m9qa (Boyfriends) · join failed after 9.1 s: joined 33826 frames, not 33786\n  a continuation line" },
    ]);
    expect(edit(["logs", "--area", "cloud", "--since", "3650d", "--home", dir]).stdout).toContain("uploaded something else");
    // No filter: the last lines as they are.
    expect(edit(["logs", "-n", "1", "--home", dir]).stdout).toContain("done in 4 min 12 s");
  } finally {
    cleanup();
  }
});
