// Cloud calls in the timings (cloud.ts, Dec 2): a small call is counted under the span that asked, or in the minute's
// own `cloud` job when none did, said in the log as one line only when some of it was slow; a big transfer is a span
// with its bytes and MB/s; a slow call no longer adds "cloud: head took 2.1 s" to the log.

import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";
import * as fs from "node:fs";

import * as cloud from "../src/cloud.ts";
import * as diag from "../src/diag.ts";
import { join } from "../src/paths.ts";
import * as trace from "../src/trace.ts";
import * as traceRead from "../src/trace_read.ts";
import { scratch } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  cloud.timing.sleep = async () => {};
});

afterAll(() => {
  restore();
  mock.stop();
});

afterEach(() => {
  cloud.endMinute();
  trace.resetForTests();
});

async function written(home: string): Promise<trace.SpanRecord[]> {
  await trace.flush();
  return traceRead.read(join(home, "logs"));
}

const cloudLines = (since: number) => diag.lines(2000).filter((line) => line.at >= since && line.area === "cloud");

test("an import's cloud calls are counted under it, and its big upload is a stage with its bytes and speed", async () => {
  const { dir, cleanup } = scratch("trace-cloud");
  try {
    trace.openFile(dir);
    const small = join(dir, "small.json");
    const big = join(dir, "big.mp4");
    fs.writeFileSync(small, "{}");
    fs.writeFileSync(big, new Uint8Array(9 * 1024 * 1024).fill(7));
    const job = trace.job("import", "script import", { id: "import-c1", subject: "p1" });
    await trace.within(job, async () => {
      await cloud.head("edit/originals/sha256/aa/a.mp4");
      await cloud.head("edit/originals/sha256/aa/b.mp4");
      await cloud.uploadFile(small, "edit/chats/p1.json");
      await cloud.uploadFile(big, "edit/originals/sha256/bb/big.mp4");
    });
    job.end();
    const spans = await written(dir);
    const heads = spans.find((span) => span.name === "r2 head");
    expect(heads).toMatchObject({ job: "import-c1", parent: "import-c1", n: 2 });
    expect(spans.find((span) => span.name === "upload (small)")).toMatchObject({ job: "import-c1", n: 1 });
    const upload = spans.find((span) => span.name === "upload");
    expect(upload).toMatchObject({ job: "import-c1", parent: "import-c1", outcome: "ok" });
    expect(upload?.attrs?.bytes).toBe(9 * 1024 * 1024);
    expect(typeof upload?.attrs?.["MB/s"]).toBe("number");
    // Nothing went to the minute's own job.
    expect(spans.some((span) => span.kind === "cloud")).toBe(false);
  } finally {
    cleanup();
  }
});

test("calls nobody's span asked for go to the minute's cloud job, and one slow call is the minute's one line, not a line of its own", async () => {
  const { dir, cleanup } = scratch("trace-cloud");
  const since = Date.now();
  try {
    trace.openFile(dir);
    await cloud.head("edit/originals/sha256/aa/a.mp4");
    cloud.endMinute();
    // Quick and fine: in the timings only.
    expect(cloudLines(since)).toEqual([]);
    mock.on("POST", "/v1/cloud/r2/head", async () => {
      await new Promise((resolve) => setTimeout(resolve, 2100));
      return Response.json({ exists: false });
    }, 1);
    await cloud.head("edit/originals/sha256/aa/slow.mp4");
    await cloud.head("edit/originals/sha256/aa/c.mp4");
    cloud.endMinute();
    const said = cloudLines(since).map((line) => line.message);
    expect(said.some((line) => line.startsWith("cloud: head"))).toBe(false);
    expect(said).toHaveLength(1);
    expect(said[0]).toMatch(/^2 cloud calls in .*; 1 took 2 s or more: r2 head ×1 up to 2\.\d s$/u);
    const minutes = (await written(dir)).filter((span) => span.kind === "cloud" && span.id === span.job);
    expect(minutes).toHaveLength(2);
    expect(minutes[1]?.attrs).toMatchObject({ calls: 2 });
  } finally {
    cleanup();
  }
});
