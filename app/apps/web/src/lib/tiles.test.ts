// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from "vitest";

import { keepTile, tileOf } from "./tiles";

const SRC = "/api/devices/mini-12345/api/thumbnails/t1/images/i1";

describe("a chat's picture tiles", () => {
  beforeEach(() => sessionStorage.clear());

  it("shows one just sent from this tab, and asks for any other thumbnail picture small", async () => {
    expect(tileOf(SRC)).toBe(SRC + "?small");
    await keepTile(SRC, Promise.resolve("data:image/webp;base64,AA"));
    expect(tileOf(SRC)).toBe("data:image/webp;base64,AA");
  });

  it("asks for a picture the browser couldn't draw, and leaves every other address as it is", async () => {
    await keepTile(SRC, Promise.resolve(null));
    expect(tileOf(SRC)).toBe(SRC + "?small");
    for (const src of ["blob:https://edit.spheceo.com/1", "/api/ideas/i/chat-images/c", "/api/projects/p/media/m/proxy?v=1"]) expect(tileOf(src)).toBe(src);
  });
});
