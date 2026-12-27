import { afterEach, describe, expect, it, vi } from "vitest";

import { early } from "./early";

const page = globalThis as { editEarly?: Map<string, Promise<Response>> };
const said = (text: string, status = 200) => new Response(text, { status });

describe("what the page asked before its code loaded", () => {
  afterEach(() => {
    delete page.editEarly;
    vi.restoreAllMocks();
  });

  it("is taken once, then asked for as usual", async () => {
    vi.spyOn(performance, "now").mockReturnValue(100);
    page.editEarly = new Map([["/api/projects", Promise.resolve(said("early"))]]);
    const ask = vi.fn(async () => said("asked"));
    expect(await (await early("/api/projects", ask)).text()).toBe("early");
    expect(ask).not.toHaveBeenCalled();
    expect(await (await early("/api/projects", ask)).text()).toBe("asked");
    expect(await (await early("/api/account", ask)).text()).toBe("asked");
  });

  it("is asked for again when it was refused, lost or is old", async () => {
    const ask = async () => said("asked");
    const now = vi.spyOn(performance, "now").mockReturnValue(100);
    for (const answer of [Promise.resolve(said("sign in first", 401)), Promise.reject(new TypeError("no server"))]) {
      page.editEarly = new Map([["/api/projects", answer]]);
      expect(await (await early("/api/projects", ask)).text()).toBe("asked");
    }
    now.mockReturnValue(60_000);
    page.editEarly = new Map([["/api/projects", Promise.resolve(said("a minute ago"))]]);
    expect(await (await early("/api/projects", ask)).text()).toBe("asked");
  });
});
