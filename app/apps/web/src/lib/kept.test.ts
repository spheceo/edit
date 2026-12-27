import { afterEach, beforeEach, expect, it, vi } from "vitest";

const store = new Map<string, string>();
let writes = 0;
const storage = new Proxy({} as Storage, {
  get: (_, key) =>
    ({
      getItem: (name: string) => store.get(name) ?? null,
      setItem: (name: string, value: string) => (writes++, void store.set(name, value)),
      removeItem: (name: string) => void store.delete(name),
    })[key as string],
  ownKeys: () => [...store.keys()],
  getOwnPropertyDescriptor: () => ({ enumerable: true, configurable: true }),
});

/** Edit opened: the page's code from the start, over what this computer kept. */
const opened = async () => {
  vi.resetModules();
  return import("./kept");
};
beforeEach(() => {
  store.clear();
  writes = 0;
  vi.stubGlobal("localStorage", storage);
});
afterEach(() => vi.unstubAllGlobals());

it("shows the last lists the next time Edit opens, once it knows they're this person's", async () => {
  const first = await opened();
  first.keepFor("a");
  first.keep("home.projects", ["one"]);
  const next = await opened();
  expect(next.load("home.projects", null)).toBeNull();
  expect(next.keepFor("a")).toBe(false);
  expect(next.load("home.projects", null)).toEqual(["one"]);
});

it("shows nothing of the last person's to another", async () => {
  const first = await opened();
  first.keepFor("a");
  first.keep("home.projects", ["one"]);
  const next = await opened();
  expect(next.keepFor("b")).toBe(true);
  expect(next.load("home.projects", null)).toBeNull();
  expect([...store.keys()]).toEqual(["edit.kept.who"]);
});

it("writes only what changed, and never a list too long to share the room", async () => {
  const kept = await opened();
  kept.keepFor("a");
  writes = 0;
  kept.keep("home.projects", ["one"]);
  kept.keep("home.projects", ["one"]);
  expect(writes).toBe(1);
  kept.keep("home.projects", "x".repeat(1_100_000));
  expect(store.has("edit.kept.home.projects")).toBe(false);
  expect(kept.load("home.projects", null)).toHaveLength(1_100_000);
});
