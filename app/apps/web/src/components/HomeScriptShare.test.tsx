// @vitest-environment happy-dom
// Scripts shared for review from Home, each on its own (Sphe, Nov 22: "it
// seems like there's a very weird thing around sharing multiple scripts"):
// a written script's ⋯ shares it without opening it, as an edit's row does;
// each row says how far its own share is, and one that stopped or couldn't
// start says so on its row in words, with what to do, while the others go.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { useAccount } from "../lib/account";
import type { ScriptRow } from "../lib/api";
import type { Script, ShareFailed, Sharing } from "../script/types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

const shareScript = vi.fn<(id: string) => Promise<Script>>();
vi.mock("../script/api", async (original) => {
  const real = await original<typeof import("../script/api")>();
  return { ...real, shareScript: (id: string) => shareScript(id) };
});
const { ScriptTableRow, stageOf } = await import("./Home");
const { ContextMenuHost } = await import("./ContextMenu");

const row = (id: string, title: string, extra: Partial<ScriptRow> = {}): ScriptRow =>
  ({ id, title, rev: 1, updatedAt: 1, updatedBy: null, createdBy: null, project: null, handoff: null, clips: 4, durationMs: 600_000, built: true, style: null, ...extra }) as ScriptRow;

const SENDING: Sharing = { startedAt: 1, stage: "uploading the footage 46%", version: 2, progress: 0.46, leftS: 240, steps: [{ kind: "check", state: "done" }, { kind: "script", state: "done" }, { kind: "footage", state: "current", total: 100, done: 46 }, { kind: "publish", state: "waiting" }] };
const PUBLISHING: Sharing = { startedAt: 1, stage: "publishing", version: 1, progress: null, leftS: null, steps: [{ kind: "script", state: "done" }, { kind: "publish", state: "current" }] };

let root: Root | null = null;
let container: HTMLDivElement;
beforeEach(() => {
  useAccount.setState({ account: { person: { email: "a@b.c", name: "A", image: null }, perms: [], admin: true } as never });
  shareScript.mockReset();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
});

const settle = () =>
  act(async () => {
    for (let n = 0; n < 10; n++) await Promise.resolve();
  });

type Given = { script: ScriptRow; sharing?: Sharing | null; shareFailed?: ShareFailed | null };
function show(rows: Given[]) {
  act(() =>
    root!.render(
      <>
        {rows.map((one) => (
          <div key={one.script.id} data-row={one.script.id}>
            <ScriptTableRow script={one.script} writing={false} sharing={one.sharing ?? null} shareFailed={one.shareFailed ?? null} here fresh={null} onChanged={() => {}} />
          </div>
        ))}
        <ContextMenuHost />
      </>,
    ),
  );
}
const status = (id: string) => container.querySelector(`[data-row="${id}"] [role=cell]:nth-child(2)`)?.textContent?.trim() ?? "";
const menuItems = () => [...document.querySelectorAll("[data-menu] [role=menuitem], [data-menu] button")].map((one) => one.textContent?.trim() ?? "");
async function shareFromMenu(id: string) {
  act(() => container.querySelector<HTMLButtonElement>(`[data-row="${id}"] button[title=More]`)!.click());
  const item = [...document.querySelectorAll<HTMLElement>("[data-menu] [role=menuitem], [data-menu] button")].find((one) => one.textContent?.trim() === "Share for review");
  if (item === undefined) return false;
  act(() => item.click());
  await settle();
  return true;
}

describe("Home's script rows and sharing", () => {
  it("a row says how far its share is: the percent where bytes are counted, else the step in words", () => {
    show([{ script: row("a", "One"), sharing: SENDING }, { script: row("b", "Two"), sharing: PUBLISHING }]);
    expect(status("a")).toBe("Sharing 46%");
    expect(container.querySelector(`[data-row="a"] svg circle[stroke-dashoffset]`)).not.toBeNull();
    expect(status("b")).toBe("Publishing");
  });

  it("a share that stopped is said on its row in plain words, with what to do, and the row shares it again", async () => {
    // Nov 22, a MacBook Air in the real window: the row read a file name and the network library's own message.
    show([{ script: row("a", "One"), shareFailed: { error: "proxy.mp4 didn't get through (could not reach Edit's relay: The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()).", at: 1, step: "footage" } }]);
    expect(status("a")).toBe("Share againSharing stopped while sending the footage. Edit couldn't reach the internet. Check your Wi-Fi or connection.");
    shareScript.mockResolvedValue({ id: "a", sharing: SENDING } as unknown as Script);
    act(() => container.querySelector<HTMLButtonElement>('[data-row="a"] button[title="Share it again"]')!.click());
    await settle();
    expect(shareScript).toHaveBeenCalledWith("a");
    expect(status("a")).toBe("Sharing 46%");
  });

  it("a stop nothing recognises keeps its own words, without file names or the library's tail; a full disk says to make room", () => {
    show([
      { script: row("a", "One"), shareFailed: { error: "proxy.mp4 changed while uploading. For more information, pass `verbose: true` in the second argument to fetch().", at: 1, step: "footage" } },
      { script: row("b", "Two"), shareFailed: { error: "ENOSPC: no space left on device, write", at: 1, step: "fetch" } },
    ]);
    expect(status("a")).toBe("Share againSharing stopped while sending the footage. Its preview changed while uploading.");
    expect(status("b")).toMatch(/^Share againSharing stopped while bringing its preview to .+\. Your computer's disk is full\. Free some space/);
  });

  it("a cancelled share says Cancelled on its row, with Share again, until the next share", () => {
    show([{ script: row("a", "One"), shareFailed: { error: "Cancelled.", at: 1, why: "cancelled" } }]);
    expect(status("a")).toBe("Share againCancelled.");
  });

  it("a share refused before it began says only the refusal, and Share again only on a row that can share", () => {
    const waiting = { error: "Its preview is still going up to the cloud. Share it again once it's there.", at: 1, why: "refused" as const };
    show([{ script: row("a", "One"), shareFailed: waiting }, { script: row("d", "Four", { built: false, clips: 1 }), shareFailed: { ...waiting, error: "Write the script before sharing it." } }]);
    expect(status("a")).toBe("Share againIts preview is still going up to the cloud. Share it again once it's there.");
    expect(status("d")).not.toContain("Share again");
    expect(status("d")).toContain("Write script");
    expect(status("d")).toContain("Write the script before sharing it.");
  });

  it("three scripts shared from their menus start three shares, each row its own; one that can't start says why on its row, the others go", async () => {
    shareScript.mockImplementation(async (id) => {
      if (id === "c") throw new Error("Claude is still working on this script. Share it when that's done.");
      return { id, sharing: id === "a" ? SENDING : PUBLISHING } as unknown as Script;
    });
    // "d" isn't written yet: nothing for a reviewer, so its menu doesn't offer it.
    show([{ script: row("a", "One") }, { script: row("b", "Two") }, { script: row("c", "Three") }, { script: row("d", "Four", { built: false, clips: 1 }) }]);
    expect(await shareFromMenu("a")).toBe(true);
    expect(await shareFromMenu("b")).toBe(true);
    expect(await shareFromMenu("c")).toBe(true);
    expect(await shareFromMenu("d")).toBe(false);
    expect(menuItems()).not.toContain("Share for review");
    expect(shareScript.mock.calls.map(([id]) => id)).toEqual(["a", "b", "c"]);
    expect(status("a")).toBe("Sharing 46%");
    expect(status("b")).toBe("Publishing");
    expect(status("c")).toBe("Share againClaude is still working on this script. Share it when that's done.");
    expect(status("d")).toContain("Write script");
  });
});

describe("Whether a script is ready to edit", () => {
  const stage = (script: ScriptRow, more: { writing?: boolean } = {}) => stageOf({ at: 1, local: null, cloud: null, script, ...more }, undefined);

  it("a written script is ready once its check found nothing left, and one from before there were checks as it was", () => {
    expect(stage(row("a", "One"))).toBe("ready");
    expect(stage(row("a", "One", { readiness: { state: "ready", reasons: [] } }))).toBe("ready");
    expect(stage(row("a", "One", { built: false }))).toBe("toscript");
  });

  it("one still being checked says Writing, on a computer that isn't the one writing it too", () => {
    const script = row("a", "One", { readiness: { state: "writing", reasons: [] } });
    expect(stage(script)).toBe("scripting");
    show([{ script }]);
    expect(status("a")).toBe("Writing");
  });

  it("one with something left says what beneath, and its edit can still be started", () => {
    const script = row("a", "One", { readiness: { state: "attention", reasons: ["None of “Park” is in the script.", "7 rewrites to accept or decline."] }, runFailed: { at: 1, error: "It stopped." } });
    expect(stage(script)).toBe("attention");
    show([{ script }]);
    expect(status("a")).toBe("Start editNone of “Park” is in the script. 7 rewrites to accept or decline.");
  });
});

// An edit made from Home was imported and then sat there: nobody had told its agent to start.
it("starts an edit from its script's row with the message that sets its agent going", async () => {
  const fetched = vi.fn(async (_url: string, _init?: RequestInit) => Response.json({ project: "p1" }));
  vi.stubGlobal("fetch", fetched);
  try {
    show([{ script: row("s1", "A case") }]);
    const start = [...container.querySelectorAll("button")].find((one) => one.textContent?.includes("Start edit"))!;
    act(() => start.click());
    await settle();
    const made = fetched.mock.calls.find(([url]) => String(url).includes("/handoff/s1/import"));
    expect(JSON.parse(String(made?.[1]?.body))).toEqual({ prompt: "Start the editing workflow." });
  } finally {
    vi.unstubAllGlobals();
  }
});
