// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
// happy-dom's Web Animations reject when cancelled; motion animates by itself without them.
delete (Element.prototype as { animate?: unknown }).animate;

import type { Account } from "../lib/account";
import { useChannels } from "../lib/channels";
import { FindBar, isPerson, NothingHere, passes, useFilters, type Filters } from "./FindBar";

const DAY = 24 * 3600_000;
const account = { person: { sub: "me", name: "Ann Lee" } } as unknown as Account;
const now = Date.now();
const items = [
  { at: now - DAY, mine: true, kind: null, channel: "ted" },
  { at: now - 2 * DAY, mine: false, kind: null, channel: "snax" },
  { at: now - 20 * DAY, mine: true, kind: null, channel: "snax" },
];

let filters: Filters;
let node: HTMLDivElement;
let root: Root;
const count = (by: Parameters<typeof passes>[1]) => items.filter((item) => passes(item, by)).length;

function Page() {
  filters = useFilters(account);
  return (
    <>
      <FindBar query="" onQuery={vi.fn()} placeholder="Search" filters={filters} channels={["ted", "snax", "none"].map((value) => ({ value, count: count({ ...filters, channel: value }) }))} searching={false} />
      <NothingHere filters={filters} count={count} otherwise="Nothing at all" />
    </>
  );
}
const button = (words: RegExp) => [...node.querySelectorAll("button")].find((one) => words.test(one.textContent ?? ""));
const press = (words: RegExp) => act(() => button(words)!.click());

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  useChannels.setState({ channels: ["ted", "snax", "none"].map((key) => ({ key, title: key, avatar: null })) as never });
  node = document.createElement("div");
  document.body.append(node);
  root = createRoot(node);
  act(() => root.render(<Page />));
});
afterEach(() => {
  act(() => root.unmount());
  node.remove();
});

describe("Home's filter", () => {
  it("starts on yours, this week, and offers only the channels with something in the list", () => {
    expect(count(filters)).toBe(1);
    press(/^Mine · This week$/);
    expect(button(/^t?ted1$/i)).toBeDefined();
    expect(button(/none/)).toBeUndefined();
    expect(button(/snax/)).toBeUndefined();
    press(/^Everyone$/);
    // Still open: the rest of it is set in the same place.
    expect(button(/snax1$/)).toBeDefined();
    press(/snax1$/);
    expect(filters).toMatchObject({ mine: false, channel: "snax", period: "week" });
    press(/snax1$/);
    expect(filters.channel).toBeNull();
    expect(localStorage.getItem("edit.home.mine")).toBe("0");
  });

  it("an empty list says why and shows what there is in one press", () => {
    act(() => filters.setChannel("snax"));
    expect(count(filters)).toBe(0);
    expect(node.textContent).toContain("Nothing for snax this week");
    press(/^Show every channel/);
    expect(count(filters)).toBe(1);
  });

  it("knows a person by their sign-in, and an older record by its name", () => {
    expect(isPerson(account, { sub: "me", name: "Someone" })).toBe(true);
    expect(isPerson(account, { sub: "other", name: "Ann Lee" })).toBe(false);
    expect(isPerson(account, { name: "ann lee" })).toBe(true);
    expect(isPerson(null, { name: "ann lee" })).toBe(false);
  });
});
