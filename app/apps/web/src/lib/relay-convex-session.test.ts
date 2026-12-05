// The relay's live reads on Convex (apps/relay/src/backend/convex.ts `ConvexSession`), with Convex's client stood in:
// it signs in once, keeps the token it was given until it asks for another, and is signed in again with a renewed
// token only when Convex gave the sign-in up. Dec 6, the dev relay: signing in again on every renewed token, and
// Convex's client asking for a fresh token as soon as it was signed in, made a loop of renewals (~3 a second per Edit).

import { afterEach, describe, expect, it, vi } from "vitest";

import { ConvexSession } from "../../../relay/src/backend/convex";

const clients: FakeClient[] = [];

class FakeClient {
  options: Record<string, unknown>;
  signIns: { fetch: (args: { forceRefreshToken: boolean }) => Promise<string | null | undefined>; onChange: (ok: boolean) => void }[] = [];
  constructor(_url: string, options: Record<string, unknown>) {
    this.options = options;
    clients.push(this);
  }
  setAuth(fetch: FakeClient["signIns"][number]["fetch"], onChange: FakeClient["signIns"][number]["onChange"]) {
    this.signIns.push({ fetch, onChange });
  }
  onUpdate() {
    return () => {};
  }
  connectionState() {
    return { isWebSocketConnected: true };
  }
  async close() {}
}

afterEach(() => void clients.splice(0));

describe("the relay's Convex session", () => {
  it("reuses the token it signed in with, is left alone on a renewal while Convex holds its sign-in, and signs in again once Convex gave it up", async () => {
    let held = "t1";
    const fresh = vi.fn(async () => "fresh");
    const session = new ConvexSession("https://deployment.convex.test", { token: () => held, fresh }, (url, options) => new FakeClient(url, { ...options }) as never);
    session.watch("farm", "mine", { machineId: "m" }, () => {}, () => {});
    const client = clients[0]!;
    // Convex's client keeps the token it was given until it runs out, not asking for a fresh one at once.
    expect(client.options.initialAuthTokenReuse).toBe(true);
    expect(client.signIns).toHaveLength(1);
    expect(await client.signIns[0]!.fetch({ forceRefreshToken: false })).toBe("t1");
    expect(await client.signIns[0]!.fetch({ forceRefreshToken: true })).toBe("fresh");
    client.signIns[0]!.onChange(true);
    expect(session.healthy()).toBe(true);
    // Renewed while Convex holds the sign-in: not signed in again (Convex asks for the newer one when it needs it).
    held = "t2";
    session.renewed("t2");
    expect(client.signIns).toHaveLength(1);
    // Convex gave it up (Dec 5: it never asks again): the next renewed token signs it in again, once.
    client.signIns[0]!.onChange(false);
    expect(session.healthy()).toBe(false);
    session.renewed("t3");
    expect(client.signIns).toHaveLength(2);
    session.renewed("t3");
    expect(client.signIns).toHaveLength(2);
    session.close();
  });
});
