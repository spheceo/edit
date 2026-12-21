// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { api } from "../lib/api";
import { agentWords, coverWords, MissingCloud, missingTiming, missingWords, useEditMissing } from "./MissingCloud";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
delete (Element.prototype as { animate?: unknown }).animate;

let root: Root | null = null;
const real = { ...missingTiming };
afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
  Object.assign(missingTiming, real);
  vi.restoreAllMocks();
});

function mount(node: React.ReactNode): HTMLElement {
  const host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  act(() => root!.render(node));
  return host;
}

const buttonNamed = (name: string) => [...document.querySelectorAll("button")].find((button) => button.textContent?.trim() === name);
const settle = () => act(async () => await new Promise((resolve) => setTimeout(resolve, 20)));

describe("the note's words", () => {
  it("names what didn't come in, plainly", () => {
    expect(missingWords([{ id: "a", name: "CH03-0112.avi" }])).toBe("1 recording didn't come in: CH03-0112.avi");
    expect(missingWords([{ id: "a", name: "a.mp4" }, { id: "b", name: "b.mp4" }, { id: "c", name: "c.mp4" }], "file")).toBe("3 files didn't come in: a.mp4, b.mp4 and c.mp4");
  });
});

describe("how much of the edit is missing", () => {
  const items = [
    { id: "cloud:drive:A", name: "Cell.mp4", clips: 2, at: [[12, 40], [130, 165.4]] as [number, number][] },
    { id: "cloud:drive:B", name: "Dash.mp4", clips: 1, at: [[30, 50]] as [number, number][] },
  ];

  it("counts the clips, and the time they cover once where they lie over each other", () => {
    expect(coverWords(items.slice(0, 1))).toBe("2 clips, 1:03 of the edit");
    expect(coverWords(items)).toBe("3 clips, 1:13 of the edit");
    expect(coverWords([{ id: "r2", name: "CH03.avi" }])).toBeNull();
    expect(coverWords(items, "script")).toBe("3 clips, 1:13 of the script");
  });

  it("the agent's message names each file, its clips and when they play", () => {
    const words = agentWords(items);
    expect(words).toContain("“Cell.mp4” (2 clips at 0:12–0:40, 2:10–2:45), “Dash.mp4” (1 clip at 0:30–0:50)");
    expect(words).toContain("close the gaps or cover them with other footage");
  });
});

const writeWithout = (it: "it" | "them") => `Write without ${it}`;
const writeOutcome = (it: "it" | "them") => `the script is written without ${it} for now.`;

describe("MissingCloud", () => {
  it("shows the cloud with a dot and the note under it; for trouble that passes only its one answer, named for what it does, and no Retry", () => {
    mount(<MissingCloud items={[{ id: "r2", name: "CH03-0112.avi" }]} onRetry={async () => {}} onWithout={async () => {}} without={writeWithout} outcome={writeOutcome} />);
    expect(document.querySelector("[data-testid=missing-dot]")).not.toBeNull();
    const note = document.querySelector("[role=status]")!;
    expect(note.textContent).toContain("1 recording didn't come in: CH03-0112.avi");
    expect(note.textContent).toContain("Edit keeps trying to bring it in.");
    expect([...note.querySelectorAll("button")].map((button) => button.textContent?.trim())).toEqual(["Write without it"]);
  });

  it("Retry now is there only where the person can put it right (a file not shared, deleted)", () => {
    mount(<MissingCloud items={[{ id: "r2", name: "CH03.avi", asked: true }]} onRetry={async () => {}} onWithout={async () => {}} without={writeWithout} outcome={writeOutcome} />);
    const note = document.querySelector("[role=status]")!;
    expect([...note.querySelectorAll("button")].map((button) => button.textContent?.trim())).toEqual(["Write without it", "Retry now"]);
  });

  it("a script's file laid out without: why in plain words, and another link given there fills it", async () => {
    const onLink = vi.fn(async () => {});
    const item = { id: "file:FILE3", name: "Case 3", path: "FILE3", asked: true as const, link: true as const, why: "Google Drive can't find this file: it was deleted, or in the trash." };
    mount(<MissingCloud items={[item]} noun="file" onRetry={async () => {}} onAgent={() => {}} onLink={onLink} />);
    const note = document.querySelector("[role=status]")!;
    expect(note.textContent).toContain("1 file didn't come in: Case 3");
    expect(note.textContent).toContain("use another link");
    expect(note.textContent).not.toContain("Edit keeps trying");
    act(() => buttonNamed("Use another link")!.click());
    const input = document.querySelector("input")!;
    act(() => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(input, "https://drive.google.com/file/d/COPY/view");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    act(() => buttonNamed("Use it")!.click());
    await settle();
    expect(onLink).toHaveBeenCalledWith(item, "https://drive.google.com/file/d/COPY/view");
    expect(document.querySelector("input")).toBeNull();
  });

  it("a file whose failure is the same every time, or isn't its link's, is said plainly: no raw error, no other link, no Retry (#191)", () => {
    const items = [
      { id: "file:A", name: "Axon_Body_4_Video_2025-05-01_1412_X6039AB2Y.ts", path: "A", asked: true as const, link: true as const, why: "its master isn't what it came from: its length is 308.475 where the source's is 308.352", same: true as const },
      { id: "file:B", name: "Axon_Body_4_Video_2025-05-01_1420_X6039AB2Y.ts", path: "B", asked: true as const, link: true as const, why: "the connection dropped" },
    ];
    mount(<MissingCloud items={items} noun="file" onRetry={async () => {}} onAgent={() => {}} onLink={async () => {}} />);
    const note = document.querySelector("[role=status]")!;
    expect(note.textContent).toContain("2 files didn't come in");
    // Each name once, on its own line.
    expect(note.textContent!.split("Axon_Body_4_Video_2025-05-01_1412_X6039AB2Y.ts").length - 1).toBe(1);
    expect(note.textContent).not.toContain("308.475");
    expect(note.textContent).toContain("It can't be brought in as it is");
    expect([...note.querySelectorAll("button")].map((button) => button.textContent?.trim())).toEqual(["Ask the agent to fix it", "Retry now"]);
  });

  it("Retry now asks again; a click away hides the note and the cloud brings it back", async () => {
    const onRetry = vi.fn(async () => {});
    mount(<MissingCloud items={[{ id: "r2", name: "CH03.avi", asked: true }]} onRetry={onRetry} onWithout={async () => {}} without={writeWithout} outcome={writeOutcome} />);
    await act(async () => buttonNamed("Retry now")!.click());
    expect(onRetry).toHaveBeenCalledTimes(1);
    const cloud = () => document.querySelector("button[aria-haspopup=dialog]") as HTMLButtonElement;
    act(() => void document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })));
    expect(cloud().getAttribute("aria-expanded")).toBe("false");
    act(() => cloud().click());
    expect(cloud().getAttribute("aria-expanded")).toBe("true");
  });

  it("its answer is confirmed first, saying what it does, then applies to every one named", async () => {
    const onWithout = vi.fn(async (_ids: string[]) => {});
    mount(<MissingCloud items={[{ id: "1", name: "a.mp4" }, { id: "2", name: "b.mp4" }]} noun="video" onRetry={async () => {}} onWithout={onWithout} without={writeWithout} outcome={writeOutcome} />);
    act(() => buttonNamed("Write without them")!.click());
    expect(onWithout).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("Write without them?");
    expect(document.body.textContent).toContain("These 2 videos: the script is written without them for now.");
    const confirms = [...document.querySelectorAll("button")].filter((button) => button.textContent?.trim() === "Write without them");
    await act(async () => confirms.at(-1)!.click());
    await settle();
    expect(onWithout).toHaveBeenCalledWith(["1", "2"]);
  });
});

describe("useEditMissing", () => {
  const asked = vi.fn();
  function Harness() {
    const missing = useEditMissing("p1", 3, null);
    return missing.items.length > 0 ? <MissingCloud items={missing.items} noun="file" onRetry={missing.retry} onLink={missing.link} onAgent={asked} /> : <p>All here</p>;
  }

  it("asks while footage is missing, and the note goes once a try brings it in", async () => {
    missingTiming.pollMs = 80;
    let answers = [
      { used: 4, missing: [{ id: "m1", name: "Bodycam.mp4", path: "/gone/Bodycam.mp4" }] },
      { used: 4, missing: [] },
    ];
    const ask = vi.spyOn(api, "missingFootage").mockImplementation(async () => answers.shift() ?? { used: 4, missing: [] });
    mount(<Harness />);
    await settle();
    expect(document.body.textContent).toContain("1 file didn't come in: Bodycam.mp4");
    await act(async () => await new Promise((resolve) => setTimeout(resolve, 150)));
    expect(document.body.textContent).toContain("All here");
    expect(ask.mock.calls.length).toBeGreaterThanOrEqual(2);
    answers = [];
  });

  const lost = { id: "cloud:sha256:aa", name: "Interview.mov", path: "sha256:aa", clips: 3, at: [[0, 84]] as [number, number][], link: true as const, why: "It came from someone's disk, so it can't be downloaded again." };

  it("footage the cloud lost: how much it covers, a link that fetches it again, and no way to go on without it", async () => {
    let now: typeof lost & { coming?: true } = lost;
    vi.spyOn(api, "missingFootage").mockImplementation(async () => ({ used: 4, missing: [now] }));
    const back = vi.spyOn(api, "bringFootageBack").mockImplementation(async () => {
      now = { ...lost, coming: true };
      return { started: true };
    });
    mount(<Harness />);
    await settle();
    const note = document.querySelector("[role=status]")!;
    expect(note.textContent).toContain("3 clips, 1:24 of the edit");
    expect(note.textContent).toContain("comes back by itself once they open this project");
    expect([...note.querySelectorAll("button")].map((button) => button.textContent?.trim())).toEqual(["Use another link", "Ask the agent to fix it"]);
    act(() => buttonNamed("Use another link")!.click());
    const input = document.querySelector("input")!;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "https://youtu.be/NEW");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    act(() => buttonNamed("Use it")!.click());
    await settle();
    expect(back).toHaveBeenCalledWith("p1", { "sha256:aa": "https://youtu.be/NEW" });
    expect(document.querySelector("[role=status]")!.textContent).toContain("Edit is fetching it now.");
    expect(buttonNamed("Use another link")).toBeUndefined();
  });

  it("Ask the agent to fix it hands over the clips and hides the note", async () => {
    vi.spyOn(api, "missingFootage").mockResolvedValue({ used: 4, missing: [lost] });
    mount(<Harness />);
    await settle();
    act(() => buttonNamed("Ask the agent to fix it")!.click());
    expect(asked).toHaveBeenCalledWith([lost]);
    expect(document.querySelector("button[aria-haspopup=dialog]")!.getAttribute("aria-expanded")).toBe("false");
  });

  it("asks again the moment the server says some went missing or came back", async () => {
    let missing: (typeof lost)[] = [];
    vi.spyOn(api, "missingFootage").mockImplementation(async () => ({ used: 4, missing }));
    mount(<Harness />);
    await settle();
    expect(document.body.textContent).toContain("All here");
    missing = [lost];
    act(() => void window.dispatchEvent(new CustomEvent("edit:missing", { detail: "p1" })));
    await settle();
    expect(document.body.textContent).toContain("1 file didn't come in: Interview.mov");
  });
});
