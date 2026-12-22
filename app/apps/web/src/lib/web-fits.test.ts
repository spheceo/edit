// The check before the website is deployed (scripts/web-fits.ts): what it takes as a route the web calls.
import { describe, expect, it } from "vitest";

import { aboutServer, addressesOf, calls, missingRoutes, oldestOf, oldestThatFits, routesOf, type Out } from "../../../../scripts/web-fits";

const server = `Router::new()
  .route("/api/thumbnails", get(list).post(create))
  .route(
      "/api/thumbnails/{id}/comments/{comment}",
      put(edit).delete(remove),
  )`;

describe("whether the website works with a nightly", () => {
  it("reads a server's routes and the web's addresses", () => {
    expect([...routesOf(server)]).toEqual(["GET /api/thumbnails", "POST /api/thumbnails", "PUT /api/thumbnails/{id}/comments/{comment}", "DELETE /api/thumbnails/{id}/comments/{comment}"]);
    const web = addressesOf("call(`${base(id)}/share`); machineFetch(`/api/ideas/${encodeURIComponent(id)}?at=${now}`); fetch(\"/api/activity\")");
    expect(web).toHaveLength(3);
    expect(calls(web[0]!, "/api/thumbnails/{id}/share")).toBe(true);
    expect(calls(web[1]!, "/api/ideas/{id}")).toBe(true);
    expect(calls(web[1]!, "/api/ideas/{id}/chat")).toBe(false);
    expect(calls(web[2]!, "/api/activity")).toBe(true);
  });

  it("finds only what the web calls and the nightly hasn't, leaving what the site answers itself", () => {
    const now = new Set(["GET /api/activity", "GET /api/devices", "GET /api/unused", "PUT /api/ideas/{id}"]);
    const web = ["/api/activity", "/api/devices", "/api/ideas/\0"];
    expect(missingRoutes(web, now, new Set(["GET /api/ideas/{id}"]))).toEqual(["GET /api/activity", "PUT /api/ideas/{id}"]);
    expect(missingRoutes(web, now, now)).toEqual([]);
  });

  const out = (...tags: string[]) => tags.map((tag, at) => ({ tag, at: String(at) }));

  it("answers the oldest build that fits, and none when the newest doesn't", () => {
    const tags = ["nightly-151", "nightly-152", "nightly-154", "nightly-155", "nightly-158", "nightly-160"];
    for (const [first, tag] of tags.entries()) expect(oldestThatFits(out(...tags), (one) => tags.indexOf(one) >= first)).toBe(tag);
    expect(oldestThatFits(out(...tags), () => false)).toBeNull();
    expect(oldestThatFits([], () => true)).toBeNull();
    let looks = 0;
    oldestThatFits(out(...tags), () => ++looks > 0);
    expect(looks).toBe(2);
  });

  it("never leaves people on Stable behind", () => {
    const [n151, n152, v1, n153, v2] = out("nightly-151", "nightly-152", "v0.0.1", "nightly-153", "v0.0.2") as [Out, Out, Out, Out, Out];
    // Nightlies alone, as before the first release.
    expect(oldestOf([n151, n152], [], (tag) => tag === "nightly-152")).toBe("152");
    expect(oldestOf([n151, n152], [], () => false)).toBe("early");
    // The newest release can't use it: it waits, whatever the nightlies can.
    expect(oldestOf([n151, n152, n153], [v1], (tag) => tag === "nightly-153")).toBe("held");
    expect(oldestOf([n151, n152, n153], [v1], (tag) => tag !== "nightly-151")).toBe("152 0.0.1");
    // A release after every nightly is what the nightlies are offered.
    expect(oldestOf([n151, n152, n153], [v1, v2], (tag) => tag === "v0.0.2")).toBe("154 0.0.2");
  });

  it("minds a shape the nightly doesn't send, not a constant the web brings along", () => {
    const shape = "src/a.tsx(1,2): error TS2339: Property 'coming' does not exist on type 'string'.";
    const type = `src/a.tsx(1,2): error TS2305: Module '"@edit/types/models"' has no exported member 'Missing'.`;
    const constant = `src/a.tsx(1,2): error TS2305: Module '"@edit/types/models"' has no exported member 'CODEX'.`;
    expect(aboutServer([shape, type, constant].join("\n"), "export const CODEX = 1;\nexport interface Missing {}")).toEqual([shape, type]);
  });
});
