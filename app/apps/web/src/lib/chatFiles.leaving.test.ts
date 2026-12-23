// @vitest-environment happy-dom
// Files attached and not sent are only on this page: what reloads it by itself waits for them, and another account
// signing in drops them.
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Account } from "./account";

const reload = vi.fn();
let build = "nightly-1";
const clip = () => new File(["clip"], "bodycam.mp4", { type: "video/mp4" });
const person = (sub: string, perms: string[] = ["use"]) => ({ signed_in: true, person: { sub, email: `${sub}@x.y`, name: sub, image: null }, perms, admin: false }) as unknown as Account;

beforeEach(() => {
  vi.resetModules();
  vi.useFakeTimers();
  sessionStorage.clear();
  reload.mockReset();
  vi.spyOn(location, "reload").mockImplementation(reload);
  build = "nightly-1";
  vi.stubGlobal("fetch", async (path: string) =>
    path === "/api/update" ? Response.json({ current: build, latest: null, channel: "nightly", phase: "idle", progress: 0, error: null, enabled: true }) : new Promise(() => {}),
  );
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("an update's reload waits until they've gone, then comes by itself", async () => {
  const { attachFiles, sentFiles, takeFiles } = await import("./chatFiles");
  const { useUpdate, watchUpdates } = await import("./update");
  watchUpdates();
  await vi.advanceTimersByTimeAsync(10);
  attachFiles("project:p1", [clip()]);
  build = "nightly-2";
  useUpdate.setState({ from: "nightly-1" });
  await vi.advanceTimersByTimeAsync(180_000);
  expect(reload).not.toHaveBeenCalled();
  // Not left saying it's restarting.
  expect(useUpdate.getState()).toMatchObject({ from: null, status: { current: "nightly-2" } });
  sentFiles(takeFiles("project:p1"));
  await vi.advanceTimersByTimeAsync(60_000);
  expect(reload).toHaveBeenCalledOnce();
});

it("another account drops them; the same person, or a server still finding out who it is, doesn't", async () => {
  const { attachFiles, holdingFiles, useChatFiles } = await import("./chatFiles");
  const { useAccount } = await import("./account");
  useAccount.setState({ account: person("ann") });
  attachFiles("project:p1", [clip()]);
  useAccount.setState({ account: { ...person("ann"), person: null, signed_in: false, restoring: true } });
  useAccount.setState({ account: person("ann") });
  expect([holdingFiles(), reload.mock.calls.length]).toEqual([true, 0]);
  // New permissions start the page over, asked about first (the leave warning).
  useAccount.setState({ account: person("ann", ["use", "cloud"]) });
  expect([holdingFiles(), reload.mock.calls.length]).toEqual([true, 1]);
  useAccount.setState({ account: person("bo") });
  expect([holdingFiles(), reload.mock.calls.length]).toEqual([false, 2]);
  expect(useChatFiles.getState().chats).toEqual({});
  // Told apart by email where the login gives no id.
  const byEmail = (email: string) => ({ ...person(""), person: { sub: "", email, name: "", image: null } }) as unknown as Account;
  useAccount.setState({ account: byEmail("ann@x.y") });
  attachFiles("project:p1", [clip()]);
  useAccount.setState({ account: byEmail("bo@x.y") });
  expect(holdingFiles()).toBe(false);
});
