import { describe, expect, it } from "vitest";

import { moveOldStoredNames } from "./storedNames";

function memory(entries: Record<string, string>): Storage {
  const map = new Map(Object.entries(entries));
  return {
    get length() {
      return map.size;
    },
    key: (at: number) => [...map.keys()][at] ?? null,
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => void map.set(key, value),
    removeItem: (key: string) => void map.delete(key),
    clear: () => map.clear(),
  };
}

describe("script mode's stored settings", () => {
  it("move to their own names once, never over a newer one", () => {
    const storage = memory({ "writer.volume": "0.5", "writer-comments-sort": "newest", "writer.split": "{}", "script.split": "{\"video\":1}", "home.scripts": "[]" });
    moveOldStoredNames(storage);
    expect(storage.getItem("script.volume")).toBe("0.5");
    expect(storage.getItem("script-comments-sort")).toBe("newest");
    expect(storage.getItem("script.split")).toBe("{\"video\":1}");
    expect(storage.getItem("writer.volume")).toBeNull();
    expect(storage.getItem("writer.split")).toBeNull();
    expect(storage.getItem("home.scripts")).toBe("[]");
    moveOldStoredNames(storage);
    expect(storage.length).toBe(4);
  });
});
