// The check before the website is deployed (scripts/web-fits.ts): what it takes as a route the web calls.
import { describe, expect, it } from "vitest";

import { aboutServer, addressesOf, calls, missingRoutes, oldestThatFits, routesOf } from "../../../../scripts/web-fits";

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

  it("answers the oldest nightly that fits, and none when the newest doesn't", () => {
    const out = [151, 152, 154, 155, 158, 160];
    for (const first of out) expect(oldestThatFits(out, (nightly) => nightly >= first)).toBe(first);
    expect(oldestThatFits(out, () => false)).toBeNull();
    expect(oldestThatFits([], () => true)).toBeNull();
    let looks = 0;
    oldestThatFits(out, () => ++looks > 0);
    expect(looks).toBe(2);
  });

  it("minds a shape the nightly doesn't send, not a constant the web brings along", () => {
    const shape = "src/a.tsx(1,2): error TS2339: Property 'coming' does not exist on type 'string'.";
    const type = `src/a.tsx(1,2): error TS2305: Module '"@edit/types/models"' has no exported member 'Missing'.`;
    const constant = `src/a.tsx(1,2): error TS2305: Module '"@edit/types/models"' has no exported member 'CODEX'.`;
    expect(aboutServer([shape, type, constant].join("\n"), "export const CODEX = 1;\nexport interface Missing {}")).toEqual([shape, type]);
  });
});
