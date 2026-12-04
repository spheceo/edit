import { afterEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { createApp } from "../src/app.ts";
import { apiHeaders } from "../src/cli_client.ts";
import { mapAssets, useAssets } from "../src/http/assets.ts";
import { READER_ROUTE, readerRoutes } from "../src/cloud_media.ts";
import { API_TOKEN_HEADER, checkApiAccess, INTERNAL_API_REFUSAL, keyedPath, READER_PREFIX, SESSION_COOKIE, sessionCookieHeader } from "../src/http/host.ts";
import { Router } from "../src/http/router.ts";
import { respond } from "../src/http/server.ts";
import * as lastRun from "../src/last_run.ts";
import { Store } from "../src/store.ts";

const temps: string[] = [];
function tempHome(): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "edit-api-gate-"));
  temps.push(dir);
  return dir;
}

afterEach(() => {
  lastRun.quitting();
  while (temps.length > 0) fs.rmSync(temps.pop()!, { recursive: true, force: true });
});

describe("internal API gate", () => {
  const token = "a".repeat(48);

  test("refuses direct unauthenticated /api/* requests with 403 and guidance", async () => {
    const req = new Request("http://127.0.0.1:7700/api/projects", { headers: { host: "127.0.0.1:7700" } });
    const res = checkApiAccess(req, token);
    expect(res).not.toBeNull();
    expect(res!.status).toBe(403);
    const body = (await res!.json()) as { error: string };
    expect(body.error).toBe(INTERNAL_API_REFUSAL);
    expect(body.error).toContain("edit --help");
    expect(body.error).toContain("file an issue");
  });

  test("rejects wrong token in header, cookie, or query", () => {
    const wrong = "b".repeat(48);
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/projects", { headers: { [API_TOKEN_HEADER]: wrong } }), token)?.status).toBe(403);
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/projects", { headers: { cookie: `${SESSION_COOKIE}=${wrong}` } }), token)?.status).toBe(403);
    expect(checkApiAccess(new Request(`http://127.0.0.1:7700/api/writer/scripts/s1/proxy?token=${wrong}`), token)?.status).toBe(403);
  });

  test("allows X-Edit-Token header and edit_session cookie", () => {
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/projects", { headers: { [API_TOKEN_HEADER]: token } }), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/projects", { headers: { cookie: `other=1; ${SESSION_COOKIE}=${token}` } }), token)).toBeNull();
  });

  test("allows public /api/health, /api/window/next, non-/api paths, and ?token= on media/proxy GET/HEAD", () => {
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/health"), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/window/next?badge=0"), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/mcp", { method: "POST" }), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/"), token)).toBeNull();
    expect(checkApiAccess(new Request(`http://127.0.0.1:7700/api/writer/scripts/s1/proxy?token=${token}`), token)).toBeNull();
    expect(checkApiAccess(new Request(`http://127.0.0.1:7700/api/writer/scripts/s1/proxy?token=${token}`, { method: "HEAD" }), token)).toBeNull();
    // Cloud footage's stream, as a project's media path names it, with no token (ffmpeg, the engine, renders): read-only.
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fproxies%2Fv720%2Fyoutube%2Fx.mp4"), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fproxies%2Fx.mp4", { method: "HEAD" }), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/cloud/preview?key=x", { method: "POST" }), token)?.status).toBe(403);
    // The import's cloud footage reader, FFmpeg's reads by a keyed address: read-only, no token.
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/cloud/reader/a4de5714062a8e60bee5a3b7e11e8d89/Coach%20%5BU_O07kqpFq4%5D.mp4?from=1&to=2"), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/cloud/reader/a4de/x.mp4", { method: "POST" }), token)?.status).toBe(403);
    expect(READER_ROUTE.startsWith(READER_PREFIX)).toBe(true);
    // A path whose address is its own key (a map shot's page, its frames posted back): Chrome has no token.
    keyedPath("/api/maps/");
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/maps/k123"), token)).toBeNull();
    expect(checkApiAccess(new Request("http://127.0.0.1:7700/api/maps/k123/frame/4", { method: "POST" }), token)).toBeNull();
    // Query token does NOT unlock non-media API routes:
    expect(checkApiAccess(new Request(`http://127.0.0.1:7700/api/projects?token=${token}`), token)?.status).toBe(403);
  });

  test("respond sets edit_session HttpOnly cookie on HTML and gates /api/* end to end", async () => {
    const home = tempHome();
    const app = createApp({ store: Store.open(home), apiToken: token });
    const router = new Router<typeof app>().get("/api/ping", () => Response.json({ ok: true }));
    useAssets(mapAssets(new Map([["index.html", new TextEncoder().encode("<!doctype html><html></html>")]])));

    const page = await respond(app, router, new Request("http://127.0.0.1:7700/", { headers: { host: "127.0.0.1:7700" } }), null);
    expect(page?.status).toBe(200);
    expect(page?.headers.get("set-cookie")).toBe(sessionCookieHeader(token));

    const blocked = await respond(app, router, new Request("http://127.0.0.1:7700/api/ping", { headers: { host: "127.0.0.1:7700" } }), null);
    expect(blocked?.status).toBe(403);

    const viaCookie = await respond(
      app,
      router,
      new Request("http://127.0.0.1:7700/api/ping", { headers: { host: "127.0.0.1:7700", cookie: `${SESSION_COOKIE}=${token}` } }),
      null,
    );
    expect(viaCookie?.status).toBe(200);

    const viaHeader = await respond(
      app,
      router,
      new Request("http://127.0.0.1:7700/api/ping", { headers: { host: "127.0.0.1:7700", [API_TOKEN_HEADER]: token } }),
      null,
    );
    expect(viaHeader?.status).toBe(200);
  });

  test("FFmpeg's read of an import's cloud footage gets past the gate to the reader itself (no token)", async () => {
    const home = tempHome();
    const app = createApp({ store: Store.open(home), apiToken: token });
    const router = new Router<typeof app>();
    readerRoutes(router);
    // An address the reader never gave: the reader's own 404, not the gate's 403 (Dec 4, JJ's imports on nightly-117).
    const read = await respond(app, router, new Request("http://127.0.0.1:7700/api/cloud/reader/a4de5714062a8e60bee5a3b7e11e8d89/Coach.mp4", { headers: { host: "127.0.0.1:7700", range: "bytes=0-" } }), null);
    expect(read?.status).toBe(404);
  });

  test("lastRun.begin persists token across restarts and cli_client apiHeaders reads it", () => {
    const home = tempHome();
    const first = lastRun.begin(home, path.join(home, "no-reports"), 7799);
    expect(first).toMatch(/^[0-9a-f]{48}$/u);
    const mark = JSON.parse(fs.readFileSync(path.join(home, "logs", "running.json"), "utf8")) as { token?: string; port?: number };
    expect(mark.token).toBe(first);
    expect(mark.port).toBe(7799);
    lastRun.quitting();

    const second = lastRun.begin(home, path.join(home, "no-reports"), 7799);
    expect(second).toBe(first);

    // Simulate another process holding running.json so runningMark accepts it.
    fs.writeFileSync(
      path.join(home, "logs", "running.json"),
      JSON.stringify({ pid: process.ppid, started: Date.now(), build: "test", port: 7799, token: second }),
    );
    expect(apiHeaders({ "content-type": "application/json" }, home, 7799)).toEqual({
      [API_TOKEN_HEADER]: second,
      "content-type": "application/json",
    });
  });
});
