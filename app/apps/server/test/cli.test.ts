import { expect, test } from "bun:test";

import * as fs from "node:fs";
import * as os from "node:os";
import * as nodePath from "node:path";

import { HELP, mcpText, signInStatusLine, startsServer, wslDriverWanted } from "../src/cli.ts";
import { queueLines } from "../src/cli_agent_control.ts";
import { exampleOf, helpOf, pictureFiles, seconds } from "../src/cli_tool.ts";
import TOOLS from "../src/mcp/tools.json" with { type: "json" };
import { VERSION } from "../src/version.ts";

const MAIN = nodePath.join(import.meta.dir, "../src/main.ts");

function edit(args: string[], env: Record<string, string> = {}) {
  // The words, not the terminal: a parent FORCE_COLOR makes Bun color console.error, and the help is compared byte for byte.
  const { FORCE_COLOR: _forced, ...plain } = process.env;
  const run = Bun.spawnSync([process.execPath, MAIN, ...args], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    env: { ...plain, NO_COLOR: "1", ...env },
  });
  return { code: run.exitCode, stdout: run.stdout.toString(), stderr: run.stderr.toString() };
}

test("edit --version, help, mcp and refusals print what they should", () => {
  expect(edit(["--version"])).toEqual({ code: 0, stdout: `edit v${VERSION}\n`, stderr: "" });
  expect(edit(["-V"]).stdout).toBe(`edit v${VERSION}\n`);
  expect(edit(["help"]).stdout).toBe(HELP);
  expect(edit(["app", "--help"])).toEqual({ code: 0, stdout: HELP, stderr: "" });
  expect(edit(["serve", "--help"]).code).toBe(0);
  expect(edit(["on", "--help"]).code).toBe(0);
  expect(edit(["mcp", "--port", "7701"]).stdout).toBe(`${mcpText("7701")}\n`);
  expect(mcpText("7701")).toContain("claude mcp add --transport http edit http://127.0.0.1:7701/mcp");
  expect(edit(["nope"])).toEqual({ code: 2, stdout: "", stderr: "edit: unknown command nope (edit help lists the commands)\n" });
  expect(edit(["serve", "--port", "x"])).toMatchObject({ code: 2, stderr: "edit: --port must be a number\n" });
  expect(edit(["cloud", "backfill", "../x"])).toMatchObject({
    code: 2,
    stderr: "edit: usage: edit cloud backfill <project id> [--port N]\n",
  });
  // A dev build never updates itself.
  expect(edit(["update"]).stdout).toBe(`This build of Edit (v${VERSION}) doesn't update itself; pull and rebuild.\n`);
  // A restart's first look doesn't call a kept sign-in missing while it's still being restored (#172).
  expect(signInStatusLine({ signed_in: false, sign_in_restoring: true, person: null, admin: false })).toBe("Checking sign-in…");
  expect(signInStatusLine({ signed_in: false, person: null, admin: false })).toContain("NOT SIGNED IN");
}, 30_000);

test("every command's --help prints help and exits before anything can start (#176)", async () => {
  const commands = "status start stop host login logout whoami projects project open jobs logs timeline timings update launcher remote cloud export do tasks task machines machine on brief finish tool frame sheet frames clip thumbs thumb ideas idea import new answer feedback review stills agents steer queue pause resume chat lessons channel channels remember events wait watches hold release take models render scripts script card done cache clean footage clips media effect app serve mcp support version".split(" ");
  const home = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-help-"));
  const port = String(sparePort());
  try {
    // A few at once, so the check is quick without opening dozens of Bun processes at once.
    for (let at = 0; at < commands.length; at += 8) {
      const answers = await Promise.all(commands.slice(at, at + 8).map(async (command) => ({ command, ...(await editAsync([command, "--help", "--port", port, "--home", home])) })));
      for (const answer of answers) {
        expect({ command: answer.command, code: answer.code, stderr: answer.stderr }).toEqual({ command: answer.command, code: 0, stderr: "" });
        expect(answer.stdout.trim()).not.toBe("");
      }
    }
    // No Edit, window, job or data directory side effect: help is only a print.
    expect(fs.readdirSync(home)).toEqual([]);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
}, 60_000);

test("edit serve starts itself again with WSL's graphics card driver chosen only under WSL, and only once", () => {
  expect(wslDriverWanted({}, true, "linux")).toBe(true);
  // Started again with it (or chosen otherwise): as it is.
  expect(wslDriverWanted({ GALLIUM_DRIVER: "d3d12" }, true, "linux")).toBe(false);
  expect(wslDriverWanted({ GALLIUM_DRIVER: "llvmpipe" }, true, "linux")).toBe(false);
  // Linux off WSL, and a Mac: never.
  expect(wslDriverWanted({}, false, "linux")).toBe(false);
  expect(wslDriverWanted({}, true, "darwin")).toBe(false);
});

/** A port nothing listens on now. */
function sparePort(): number {
  const probe = Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { data() {} } });
  const { port } = probe;
  probe.stop(true);
  return port;
}

async function editAsync(args: string[]): Promise<{ code: number; stdout: string; stderr: string }> {
  const { FORCE_COLOR: _forced, ...plain } = process.env;
  const child = Bun.spawn([process.execPath, MAIN, ...args], { stdin: "ignore", stdout: "pipe", stderr: "pipe", env: { ...plain, NO_COLOR: "1" } });
  const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  return { code, stdout, stderr };
}

test("the agent queue command lists one numbered message a line", () => {
  expect(queueLines([])).toBe("No messages queued");
  expect(queueLines([{ id: "q1", text: "Make it red\nand stop", at: 1 }])).toBe("1. Make it red and stop  (q1)");
});

test("commands that only read never start Edit; the ones that ask it to do something do (#21)", () => {
  for (const command of ["status", "whoami", "projects", "project", "jobs", "logs", "tasks", "machines", "cache", "stop", "queue"]) expect(startsServer(command, [])).toBe(false);
  expect(startsServer(undefined, [])).toBe(false);
  expect(startsServer("--json", [])).toBe(false);
  for (const command of ["start", "login", "open", "export", "do", "frame", "sheet", "steer", "pause", "resume"]) expect(startsServer(command, ["x"])).toBe(true);
  expect(startsServer("tool", ["render_frame"])).toBe(true);
  expect(startsServer("tool", ["--list"])).toBe(false);
  expect(startsServer("tool", ["render_frame", "--help"])).toBe(false);
  expect(startsServer("footage", ["pull", "x"])).toBe(true);
  expect(startsServer("footage", ["where", "x"])).toBe(false);
  expect(startsServer("clips", ["p"])).toBe(false);
  expect(startsServer("media", ["p"])).toBe(false);
  expect(startsServer("channels", [])).toBe(false);
  expect(startsServer("effect", ["p", "name", "show"])).toBe(false);
  expect(startsServer("effect", ["p", "name", "set", "x=1"])).toBe(true);
  // Another command (a new one): a call that changes something starts it, a read doesn't (cli_client.ts api).
  expect(startsServer("brand-new", [])).toBeNull();
  const home = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-cli-"));
  try {
    const port = String(sparePort());
    for (const command of ["whoami", "projects", "jobs"]) {
      expect(edit([command, "--port", port, "--home", home])).toMatchObject({ code: 2, stderr: `edit: Edit isn't running on :${port} (edit start starts it)\n` });
    }
    expect(edit(["status", "--port", port, "--home", home]).stdout).toBe(`Edit isn't running on :${port} (edit start starts it) · host mode off\n`);
    expect(edit(["stop", "--port", port, "--home", home]).stdout).toBe("Edit isn't running\n");
    // Nothing was started: no log, no job, no mark.
    expect(fs.readdirSync(home)).toEqual([]);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
}, 60_000);

test("a server too busy to answer is running: status says so with its pid, and stop stops it from outside after a grace (#20)", async () => {
  const dir = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-cli-busy-"));
  const home = nodePath.join(dir, "home");
  const port = sparePort();
  // A stand-in for Edit with its one thread held (an effect's render): it takes connections, marks itself running as
  // Edit does (last_run.ts), and answers nothing.
  const script = nodePath.join(dir, "busy.ts");
  fs.writeFileSync(
    script,
    `import * as fs from "node:fs";
Bun.serve({ hostname: "127.0.0.1", port: ${port}, fetch: () => Response.json({ name: "edit" }) });
fs.mkdirSync(${JSON.stringify(nodePath.join(home, "logs"))}, { recursive: true });
fs.writeFileSync(${JSON.stringify(nodePath.join(home, "logs", "running.json"))}, JSON.stringify({ pid: process.pid, started: Date.now(), build: "test", port: ${port} }));
console.log("held");
const until = Date.now() + 120_000;
while (Date.now() < until) {}
`,
  );
  const busy = Bun.spawn([process.execPath, script], { stdin: "ignore", stdout: "pipe", stderr: "inherit" });
  try {
    const reader = busy.stdout.getReader();
    expect(new TextDecoder().decode((await reader.read()).value)).toContain("held");
    const status = await editAsync(["status", "--port", String(port), "--home", home]);
    expect(status.stdout).toBe(`Edit runs on :${port} (pid ${busy.pid}) but hasn't answered for 10 s: busy (edit logs says with what) · host mode off\n`);
    // A read waits its turn rather than starting a second server; `edit start` says it's running, never starts one.
    const stopped = await editAsync(["stop", "--port", String(port), "--home", home]);
    expect(stopped.stdout).toBe(`Edit stopped (too busy to stop when asked: stopped from outside, pid ${busy.pid})\n`);
    expect(await busy.exited).not.toBe(0);
  } finally {
    busy.kill("SIGKILL");
    fs.rmSync(dir, { recursive: true, force: true });
  }
}, 90_000);

test("edit tool lists the tools, shows one's arguments with an example, and answers pictures as files (#27)", () => {
  const list = edit(["tool", "--list"]);
  expect(list.code).toBe(0);
  expect(list.stdout).toMatch(/^render_frame +Render one frame exactly as it will export and return it as an image\.$/mu);
  expect(JSON.parse(edit(["tool", "--list", "--json"]).stdout).length).toBe(TOOLS.length);
  const help = edit(["tool", "contact_sheet", "--help"]);
  expect(help.stdout).toContain("contact_sheet: Render evenly spaced frames");
  expect(help.stdout).toMatch(/^count\? +integer +Frames, max 24 \(default 12\)\.$/mu);
  expect(help.stdout).toContain("Example: edit tool contact_sheet '{\"columns\":1,\"count\":12}' --project <id>");
  expect(edit(["tool", "nope", "--help"])).toMatchObject({ code: 2, stderr: "edit: no tool nope (edit tool --list lists them)\n" });
  const renderFrame = (TOOLS as { name: string }[]).find((one) => one.name === "render_frame")!;
  expect(exampleOf(renderFrame as Parameters<typeof exampleOf>[0])).toBe(`edit tool render_frame '{"frame":1,"language":"<language>"}' --project <id>`);
  expect(helpOf(renderFrame as Parameters<typeof helpOf>[0])).toMatch(/^project_id\? +string +The project \(or --project <id>\)\.$/mu);
  expect([seconds("12.5"), seconds("1:02.5"), seconds("1:02:03"), seconds("4s")]).toEqual([12.5, 62.5, 3723, 4]);
  expect(() => seconds("soon")).toThrow("isn't a time");

  const dir = fs.mkdtempSync(nodePath.join(os.tmpdir(), "edit-cli-pictures-"));
  try {
    const kept = nodePath.join(dir, "kept.jpg");
    fs.writeFileSync(kept, "jpeg");
    const data = Buffer.from("picture").toString("base64");
    // The server's own file for it, named in the line after it, is the answer.
    expect(pictureFiles([{ type: "text", text: "Frame 12" }, { type: "image", mimeType: "image/jpeg", data }, { type: "text", text: `(file: ${kept})` }], undefined)).toEqual([
      { type: "text", text: "Frame 12" },
      { type: "image", mimeType: "image/jpeg", file: kept, bytes: 7 },
    ]);
    // -o: written there, a second picture beside it.
    const out = nodePath.join(dir, "out", "sheet.png");
    const parts = pictureFiles([{ type: "image", mimeType: "image/png", data }, { type: "image", mimeType: "image/png", data }], out);
    expect(parts.map((part) => (part as { file: string }).file)).toEqual([out, nodePath.join(dir, "out", "sheet-2.png")]);
    expect(fs.readFileSync(out, "utf8")).toBe("picture");
    // A folder: each by its own name in it.
    const [inFolder] = pictureFiles([{ type: "image", mimeType: "image/jpeg", data }], `${dir}/`) as { file: string }[];
    expect(nodePath.dirname(inFolder!.file)).toBe(dir);
    expect(inFolder!.file).toMatch(/\/[0-9a-f]{16}\.jpg$/u);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}, 30_000);
