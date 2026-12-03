import { afterEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import * as accounts from "../src/accounts.ts";
import { createApp } from "../src/app.ts";
import { cleanFile } from "../src/clean.ts";
import * as host from "../src/host.ts";
import { Router } from "../src/http/router.ts";
import { respond } from "../src/http/server.ts";
import * as jobs from "../src/jobs.ts";
import * as keychain from "../src/keychain.ts";
import { isReal, native, useNative } from "../src/native/index.ts";
import { Store } from "../src/store.ts";
import * as tools from "../src/tools.ts";

const temps: string[] = [];
function tempDir(prefix: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  temps.push(dir);
  return dir;
}

afterEach(() => {
  while (temps.length > 0) fs.rmSync(temps.pop()!, { recursive: true, force: true });
});

describe("#58 jobs cancel invokes registered cancel handlers and clean runs never collide", () => {
  test("POST /api/host/jobs/cancel triggers jobs.cancels handler for live clean:<project> jobs", async () => {
    const home = tempDir("edit-58-cancel-");
    const app = createApp({ store: Store.open(home) });
    const router = new Router<typeof app>();
    host.routes(router);

    const key = jobs.begin(home, "clean", "proj-58", { files: 1 }, "", "cleaning 1 file");
    const cancelled: string[] = [];
    const stop = jobs.cancels((k) => {
      if (k !== key) return null;
      cancelled.push(k);
      return {};
    });
    try {
      const res = await respond(
        app,
        router,
        new Request("http://127.0.0.1:7700/api/host/jobs/cancel", {
          method: "POST",
          headers: { host: "127.0.0.1:7700", "content-type": "application/json" },
          body: JSON.stringify({ key }),
        }),
        null,
      );
      expect(res?.status).toBe(200);
      expect(cancelled).toEqual([key]);
      expect(jobs.get(home, key)).toBeUndefined();
    } finally {
      stop();
    }
  });

  test("two concurrent cleanFile runs sharing a workDir serialize cleanly without rename collisions", async () => {
    const prevNative = useNative(null);
    const tmp = tempDir("edit-58-clean-");
    try {
      native();
      if (!isReal()) return;
      const input = path.join(tmp, "sample.mp4");
      const outA = path.join(tmp, "a.mp4");
      const outB = path.join(tmp, "b.mp4");
      const workDir = path.join(tmp, "shared-chunks");

      await tools.run([
        tools.ffmpeg(),
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=#384050:s=320x180:r=15:d=6",
        "-vf",
        "drawbox=x=60:y=120:w=200:h=26:color=white@1.0:t=fill",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        input,
      ]);

      native().init({
        home: tmp,
        cacheDir: path.join(tmp, "cache"),
        ffmpeg: tools.ffmpeg(),
        ffprobe: tools.ffprobe(),
        log: () => {},
      });

      const detections = [
        {
          kind: "subs" as const,
          id: "subs1",
          hash: "a1b2",
          text: "TEST",
          bbox: [60, 120, 260, 146] as [number, number, number, number],
          frame: [320, 180] as [number, number],
          pixels: [],
          spans: [{ start: 0.5, end: 4.5, bbox: [60, 120, 260, 146] as [number, number, number, number] }],
        },
      ];

      const [resA, resB] = await Promise.all([
        cleanFile(input, outA, { method: "smooth", device: "cpu" }, { detections, workDir, chunkSeconds: 5 }),
        cleanFile(input, outB, { method: "smooth", device: "cpu" }, { detections, workDir, chunkSeconds: 5 }),
      ]);
      expect(fs.existsSync(resA.output)).toBe(true);
      expect(fs.existsSync(resB.output)).toBe(true);
      const leftoverTemps = fs.readdirSync(workDir).filter((name) => name.includes(".tmp."));
      expect(leftoverTemps).toEqual([]);
    } finally {
      useNative(prevNative);
    }
  });
});

describe("#59 refresh lock, transient invalid_grant retry, and compare-and-delete", () => {
  test("keychain.removeIf preserves a rotated token written by another server", async () => {
    const dir = tempDir("edit-59-keychain-");
    const prevEnv = process.env.EDIT_KEYCHAIN_FILE;
    process.env.EDIT_KEYCHAIN_FILE = path.join(dir, "keychain.json");
    keychain.forgetStores();
    try {
      await keychain.set(dir, "token-old-1111");
      await keychain.set(dir, "token-new-2222");
      expect(await keychain.removeIf(dir, "token-old-1111")).toBe(false);
      expect(await keychain.get(dir)).toBe("token-new-2222");
      expect(await keychain.removeIf(dir, "token-new-2222")).toBe(true);
      expect(await keychain.get(dir)).toBeNull();
    } finally {
      if (prevEnv === undefined) delete process.env.EDIT_KEYCHAIN_FILE;
      else process.env.EDIT_KEYCHAIN_FILE = prevEnv;
      keychain.forgetStores();
    }
  });

  test("transient invalid_grant keeps credentials, retries once, and recovers when rotated or accepted on retry", async () => {
    const dir = tempDir("edit-59-accounts-");
    const prevKeychain = process.env.EDIT_KEYCHAIN_FILE;
    const prevAccountsUrl = process.env.EDIT_ACCOUNTS_URL;
    const prevRetryMs = accounts.retryTiming.invalidGrantMs;
    process.env.EDIT_KEYCHAIN_FILE = path.join(dir, "keychain.json");
    accounts.retryTiming.invalidGrantMs = 20;
    keychain.forgetStores();
    accounts.resetForTests();

    const jwt = (claims: Record<string, unknown>) =>
      `${Buffer.from(JSON.stringify({ alg: "EdDSA" })).toString("base64url")}.${Buffer.from(
        JSON.stringify({ sub: "user-59", exp: Math.floor(Date.now() / 1000) + 3600, ...claims }),
      ).toString("base64url")}.sig`;

    let calls = 0;
    const srv = Bun.serve({
      port: 0,
      async fetch(req) {
        const body = (await req.json()) as { refresh_token?: string };
        calls += 1;
        if (calls === 1 && body.refresh_token === "flaky-token-1111") {
          return Response.json({ error: "invalid_grant", error_description: "Token rotated" }, { status: 400 });
        }
        return Response.json({
          access_token: jwt({ perms: ["use", "cloud"], email: "sphe@example.com" }),
          token_type: "Bearer",
          expires_in: 3600,
          refresh_token: "fresh-token-2222",
          user: { email: "sphe@example.com", name: "Sphe", image: null },
        });
      },
    });
    process.env.EDIT_ACCOUNTS_URL = `http://127.0.0.1:${srv.port}`;

    try {
      // Simulate a stale lock left behind by a killed server PID.
      fs.writeFileSync(path.join(dir, ".sign-in.lock"), JSON.stringify({ pid: 999_999_999, at: Date.now() - 60_000, tag: "dead" }));
      await keychain.set(dir, "flaky-token-1111");
      await accounts.renew(dir);

      expect(calls).toBe(2);
      expect(accounts.status()).toMatchObject({ signed_in: true, person: { email: "sphe@example.com" } });
      expect(await keychain.get(dir)).toBe("fresh-token-2222");
      expect(fs.existsSync(path.join(dir, ".sign-in.lock"))).toBe(false);
    } finally {
      accounts.retryTiming.invalidGrantMs = prevRetryMs;
      accounts.resetForTests();
      void srv.stop(true);
      if (prevKeychain === undefined) delete process.env.EDIT_KEYCHAIN_FILE;
      else process.env.EDIT_KEYCHAIN_FILE = prevKeychain;
      if (prevAccountsUrl === undefined) delete process.env.EDIT_ACCOUNTS_URL;
      else process.env.EDIT_ACCOUNTS_URL = prevAccountsUrl;
      keychain.forgetStores();
    }
  });
});
