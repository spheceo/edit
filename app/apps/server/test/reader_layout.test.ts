// The loopback reader's first look at a file (its size and index, `layoutOf`) has a time limit: a cloud that took the
// request and never answered held every cut of that file waiting for good (Nov 21 audit).

import { expect, test } from "bun:test";
import * as http from "node:http";

import type { App } from "../src/app.ts";
import * as cloudMedia from "../src/cloud_media.ts";
import { Router, serving, type RouteContext } from "../src/http/router.ts";

test("a cloud that never answers the reader's look at a file ends that read, rather than holding it for good", async () => {
  const silent = http.createServer(() => {});
  await new Promise<void>((resolve) => silent.listen(0, "127.0.0.1", resolve));
  const port = (silent.address() as { port: number }).port;
  const before = cloudMedia.readerTiming.layoutMs;
  cloudMedia.readerTiming.layoutMs = 200;
  try {
    const reader = await cloudMedia.readerFor({ key: "edit/originals/test/never/a.mp4", name: "a.mp4" } as Parameters<typeof cloudMedia.readerFor>[0], `http://127.0.0.1:${port}/never.mp4`);
    try {
      // Ended without footage (the connection dropped: FFmpeg reads again), never left waiting.
      const read = fetch(reader.url, { headers: { range: "bytes=0-" } }).then(
        async (answer) => (answer.status === 206 ? "footage" : (await answer.arrayBuffer().catch(() => null), "ended")),
        () => "ended",
      );
      expect(await Promise.race([read, Bun.sleep(3_000).then(() => "still waiting")])).toBe("ended");
    } finally {
      reader.release();
    }
  } finally {
    cloudMedia.readerTiming.layoutMs = before;
    silent.closeAllConnections();
    silent.close();
  }
});

// One port per Edit (Nov 30): where Edit's server listens, the reader is a route on it, not a listener of its own.
test("the reader answers FFmpeg on Edit's own port, as a route, a range at a time", async () => {
  const bytes = new Uint8Array(4096).map((_, at) => at % 251);
  const cloud = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      const [, a, b] = /bytes=(\d+)-(\d+)/.exec(request.headers.get("range") ?? "") ?? [];
      const from = Number(a);
      const to = Math.min(Number(b), bytes.length - 1);
      return new Response(bytes.slice(from, to + 1), { status: 206, headers: { "content-range": `bytes ${from}-${to}/${bytes.length}`, "content-type": "audio/wav" } });
    },
  });
  const router = new Router<App>();
  cloudMedia.readerRoutes(router);
  const edit = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const match = router.match(request.method, new URL(request.url).pathname);
      if (match.kind !== "route") return new Response(null, { status: 404 });
      return (await match.route.handler({ request, params: match.params } as unknown as RouteContext<App>))!;
    },
  });
  serving.port = edit.port!;
  try {
    const reader = await cloudMedia.readerFor({ key: "edit/originals/test/route/a.wav", name: "a.wav" } as Parameters<typeof cloudMedia.readerFor>[0], `http://127.0.0.1:${cloud.port}/a.wav`);
    try {
      expect(reader.url.startsWith(`http://127.0.0.1:${edit.port}/api/cloud/reader/`)).toBe(true);
      const answer = await fetch(reader.url, { headers: { range: "bytes=100-299" } });
      expect(answer.status).toBe(206);
      expect(answer.headers.get("content-range")).toBe(`bytes 100-299/${bytes.length}`);
      expect(new Uint8Array(await answer.arrayBuffer())).toEqual(bytes.slice(100, 300));
      // An address it never gave is nobody's.
      expect((await fetch(`http://127.0.0.1:${edit.port}/api/cloud/reader/nope/a.wav`)).status).toBe(404);
    } finally {
      reader.release();
    }
  } finally {
    serving.port = null;
    void edit.stop(true);
    void cloud.stop(true);
  }
});
