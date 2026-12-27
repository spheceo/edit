// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { copyLater, copyText } from "./clipboard";

const original = Object.getOwnPropertyDescriptor(document, "execCommand");
afterEach(() => {
  vi.unstubAllGlobals();
  document.body.replaceChildren();
  if (original) Object.defineProperty(document, "execCommand", original);
  else Reflect.deleteProperty(document, "execCommand");
});

it("uses a plain HTTP copy without leaving a hidden field or taking focus", async () => {
  vi.stubGlobal("navigator", {});
  const editor = document.createElement("input");
  document.body.append(editor);
  editor.focus();
  const copy = vi.fn(() => {
    const field = document.querySelector("textarea")!;
    field.focus();
    return field.value === "My review";
  });
  Object.defineProperty(document, "execCommand", { configurable: true, value: copy });
  expect(await copyText("My review")).toBe(true);
  expect(copy).toHaveBeenCalledWith("copy");
  expect(document.querySelector("textarea")).toBeNull();
  expect(document.activeElement).toBe(editor);
});

it("keeps the review link available when both ways to copy are refused", async () => {
  vi.stubGlobal("navigator", { clipboard: { writeText: async () => { throw new Error("denied"); } } });
  Object.defineProperty(document, "execCommand", { configurable: true, value: () => { throw new Error("denied"); } });
  expect(await copyLater(Promise.resolve("link"))).toEqual({ text: "link", copied: false });
  expect(document.querySelector("textarea")).toBeNull();
  await expect(copyLater(Promise.reject(new Error("share failed")))).rejects.toThrow("share failed");
});

it("starts a delayed link copy during the click, before sharing finishes", async () => {
  const write = vi.fn(() => Promise.resolve());
  vi.stubGlobal("navigator", { clipboard: { write } });
  vi.stubGlobal("ClipboardItem", class {});
  let finish!: (url: string) => void;
  const result = copyLater(new Promise<string>((done) => { finish = done; }));
  expect(write).toHaveBeenCalledOnce();
  finish("review");
  expect(await result).toEqual({ text: "review", copied: true });
});
