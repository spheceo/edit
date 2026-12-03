// `edit frames`/`edit clip`'s stretches, and an export brought here (cli_make.ts): linked when it's on this machine,
// fetched from the cloud once the machine that made it has put it there, against a stand-in for the running Edit.

import { afterAll, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import "../src/cli.ts";
import { target } from "../src/cli_client.ts";
import { bringExport, stretchOf } from "../src/cli_make.ts";

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "edit-cli-make-"));
afterAll(() => fs.rmSync(dir, { recursive: true, force: true }));

test("a stretch is frames [start, end) of the edit, clamped to it", () => {
  expect(stretchOf("0:10-0:12", 30, 9000)).toMatchObject({ start: 300, end: 360 });
  expect(stretchOf("300f-450f", 30, 9000)).toMatchObject({ start: 300, end: 450 });
  expect(stretchOf("1:00-9:00", 30, 2000)).toMatchObject({ start: 1800, end: 2000 });
  expect(() => stretchOf("0:10", 30, 9000)).toThrow(/isn't a stretch/u);
  expect(() => stretchOf("5:00-6:00", 30, 900)).toThrow(/none of the edit is there/u);
});

test("an export made here is linked into the folder; one made elsewhere is fetched once the cloud has it", async () => {
  const made = path.join(dir, "made", "Edit.mp4");
  fs.mkdirSync(path.dirname(made), { recursive: true });
  fs.writeFileSync(made, "here");
  expect(fs.readFileSync(await bringExport("p1-1", made, path.join(dir, "a"), () => {}), "utf8")).toBe("here");

  // A stand-in for the running Edit: not in the cloud the first time it's asked, then a link to the file.
  const bytes = new Uint8Array(300_000).fill(7);
  let asked = 0;
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(request: Request): Response {
      const url = new URL(request.url);
      if (url.pathname === "/api/health") return Response.json({ name: "edit", machine: "test", version: "0", busy: [] });
      if (url.pathname === "/api/projects/p1-1/exports/cloud") {
        expect(url.searchParams.get("name")).toBe("Far Away.mp4");
        asked += 1;
        if (asked === 1) return Response.json({ error: "Far Away.mp4 isn't in the cloud yet" }, { status: 404 });
        return Response.json({ url: `${new URL(request.url).origin}/file`, bytes: bytes.length });
      }
      if (url.pathname === "/file") return new Response(bytes);
      return new Response("no", { status: 404 });
    },
  });
  const was = { ...target };
  target.port = server.port!;
  target.home = path.join(dir, "home");
  const said: string[] = [];
  const realSleep = Bun.sleep;
  (Bun as { sleep: (ms: number) => Promise<void> }).sleep = () => realSleep(1);
  try {
    const file = await bringExport("p1-1", "/Users/someone/Movies/Far Away.mp4", path.join(dir, "b"), (_share, on) => said.push(on), "kenobi");
    expect(file).toBe(path.join(dir, "b", "Far Away.mp4"));
    expect(fs.readFileSync(file)).toEqual(Buffer.from(bytes));
    expect(fs.existsSync(`${file}.partial`)).toBe(false);
    expect(said[0]).toBe("waiting for kenobi to put Far Away.mp4 in the cloud");
    expect(said.at(-1)).toMatch(/^fetching Far Away\.mp4: 300 KB of 300 KB$/u);
  } finally {
    (Bun as { sleep: (ms: number) => Promise<void> }).sleep = realSleep;
    Object.assign(target, was);
    void server.stop(true);
  }
});
