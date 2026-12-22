// @vitest-environment node
// scripts/deploy-live.sh against a stand-in for wrangler and gh: what it puts live, and what it leaves alone.
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it } from "vitest";

const OURS = "a".repeat(40);
const LIVE = "b".repeat(40);
const script = join(import.meta.dirname, "../../../../scripts/deploy-live.sh");
let dir = "";
afterEach(() => rmSync(dir, { recursive: true, force: true }));

/** Run a deploy of OURS over these versions, GitHub saying how LIVE stands to OURS. */
function deploy(versions: { message?: string; on: string }[], status = "", what = "relay") {
  dir = mkdtempSync(join(tmpdir(), "live-deploy-"));
  const said = join(dir, "said");
  const program = (name: string, body: string) => {
    writeFileSync(join(dir, name), `#!/bin/sh\n${body}\n`);
    chmodSync(join(dir, name), 0o755);
  };
  const list = versions.map((v) => ({ metadata: { created_on: v.on }, annotations: v.message ? { "workers/message": v.message } : {} }));
  writeFileSync(join(dir, "versions"), JSON.stringify(list));
  program("wrangler", `case "$*" in *"versions list"*) cat "${dir}/versions" ;; *) echo "$*" >> "${said}" ;; esac`);
  program("gh", `[ "$2" = "repos/o/r/compare/${OURS}...${LIVE}" ] && echo ${status}`);
  const ran = spawnSync("bash", [script, what], {
    env: { ...process.env, PATH: `${dir}:${process.env.PATH ?? ""}`, GITHUB_SHA: OURS, GH_REPO: "o/r" },
    encoding: "utf8",
  });
  return { code: ran.status, out: ran.stdout, did: existsSync(said) ? readFileSync(said, "utf8").trim().split("\n") : [] };
}
const both = ["d1 migrations apply edit --remote --env=", `deploy --env= --message ${OURS}`];

it("never puts an older relay over a newer one, whose migrations it doesn't know", () => {
  // The nightly's tag was packaged for an hour while a later commit's relay went out.
  const left = deploy([{ message: LIVE, on: "2026-12-21T10:00:00Z" }], "ahead");
  expect(left.did).toEqual([]);
  expect(left.code).toBe(0);
  expect(left.out).toContain("already newer");
});

it("replaces an older relay, its migrations first", () => {
  // A secret pushed since is a version that names no commit; the code is still LIVE's.
  const versions = [
    { on: "2026-12-21T11:00:00Z" },
    { message: LIVE, on: "2026-12-21T10:00:00Z" },
    { message: "c".repeat(40), on: "2026-12-20T10:00:00Z" },
  ];
  expect(deploy(versions, "behind")).toMatchObject({ code: 0, did: both });
});

it("deploys when no version says which commit it is, as before this was recorded", () => {
  expect(deploy([{ message: "by hand", on: "2026-12-21T10:00:00Z" }])).toMatchObject({ code: 0, did: both });
});

it("stops when the live relay has changes this commit lacks, or GitHub can't say", () => {
  for (const status of ["diverged", ""]) {
    expect(deploy([{ message: LIVE, on: "2026-12-21T10:00:00Z" }], status)).toMatchObject({ code: 1, did: [] });
    rmSync(dir, { recursive: true, force: true });
  }
});

it("keeps the website by the same rule, with no migrations of its own", () => {
  const live = [{ message: LIVE, on: "2026-12-22T10:00:00Z" }];
  const left = deploy(live, "ahead", "web");
  expect(left).toMatchObject({ code: 0, did: [] });
  expect(left.out).toContain("live website is already newer");
  rmSync(dir, { recursive: true, force: true });
  expect(deploy(live, "behind", "web")).toMatchObject({ code: 0, did: [`deploy --message ${OURS}`] });
});
