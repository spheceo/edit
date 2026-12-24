import { describe, expect, it, vi } from "vitest";

import { accountAskAgainMs, accountGate, loadAccount, makesVideos, signInWithCode, useAccount, workKey, writesScripts, type Account } from "./account";

const signedIn = (perms: string[], admin = false) => ({ person: { email: "a@b.c", name: "A", image: null }, perms, admin }) as unknown as Account;

describe("what the signed-in person may do", () => {
  it("someone who only writes scripts makes no videos, so Home sends them to Scripts", () => {
    const scripter = signedIn(["use", "scripts.foia-compilation"]);
    expect([makesVideos(scripter), writesScripts(scripter)]).toEqual([false, true]);
  });

  it("`use` alone opens nothing; an admin and nobody signed in have everything", () => {
    expect([makesVideos(signedIn(["use", "cloud"])), writesScripts(signedIn(["use", "cloud"]))]).toEqual([false, false]);
    expect([makesVideos(null), writesScripts(null)]).toEqual([true, true]);
  });
});

// Sphe, Nov 21: "a channel I've given a person access to should be all they need".
describe("a channel given", () => {
  it("is all it takes for Home's edits, scripts and ideas", async () => {
    const { makesIdeas } = await import("./ideas");
    const channelOnly = signedIn(["use", "cloud", "channel.ch-ted"]);
    expect([makesVideos(channelOnly), writesScripts(channelOnly), makesIdeas(channelOnly)]).toEqual([true, true, true]);
    expect([makesVideos(signedIn(["use", "channel.ch-ted.label"])), writesScripts(signedIn(["use", "channel.ch-ted.label"]))]).toEqual([true, true]);
    expect([makesVideos(signedIn(["use", "edit.bodycam"])), writesScripts(signedIn(["use", "scripts.interrogation"]))]).toEqual([true, true]);
  });
});

// The M1 trial, Nov 22: a page loaded while a cold start restored the sign-in stayed on "Sign in to Edit", signed in.
describe("the sign-in gate", () => {
  const answer = (fields: Partial<Account>) => ({ signed_in: false, required: true, restoring: false, ...fields }) as Account;
  it("waits on the loader while the server restores its kept sign-in, asking again soon, never the sign-in screen", () => {
    const restoring = answer({ restoring: true, person: null });
    expect(accountGate(restoring, true)).toBe("waiting");
    expect(accountAskAgainMs("waiting", restoring)).toBe(500);
    expect(accountGate(answer({ restoring: false, signed_in: true }), true)).toBe("app");
    // A server that knows whose it was shows their work meanwhile, and says so again once it's restored.
    const known = answer({ ...signedIn(["use"]), restoring: true, signed_in: true });
    expect(accountGate(known, true)).toBe("app");
    expect(accountAskAgainMs("app", known)).toBe(500);
  });
  it("on the sign-in screen asks again by itself, so a sign-in that comes good shows without a reload", () => {
    const out = answer({});
    expect(accountGate(out, true)).toBe("sign-in");
    expect(accountAskAgainMs("sign-in", out)).toBe(2000);
    expect(accountAskAgainMs("app", answer({ signed_in: true }))).toBeNull();
  });
  it("leaves web approval to the gate and keeps an earlier poll from clearing the code or reloading the directory", async () => {
    const out = answer({ hosted: true, person: null, perms: [] });
    const code = { ...out, signing_in: true, device: { user_code: "ABC-123" } };
    const approved = { ...out, ...signedIn(["use"]), signed_in: true };
    const reload = vi.fn();
    let who: string | null = null;
    let finish!: (response: Response) => void;
    const request = vi.fn()
      .mockReturnValueOnce(new Promise<Response>((resolve) => { finish = resolve; }))
      .mockResolvedValueOnce(Response.json(code))
      .mockResolvedValueOnce(Response.json(approved));
    vi.stubGlobal("fetch", request);
    vi.stubGlobal("window", { location: { reload } });
    vi.stubGlobal("localStorage", { getItem: () => who, setItem: (_key: string, value: string) => { who = value; } });
    try {
      useAccount.setState({ account: out });
      const earlier = loadAccount();
      await signInWithCode();
      expect(useAccount.getState().waiting).toBe(false);
      finish(Response.json(out));
      expect(await earlier).toEqual(code);
      expect(request).toHaveBeenCalledTimes(2);
      expect(await loadAccount()).toEqual(approved);
      expect(reload).not.toHaveBeenCalled();
      useAccount.setState({ account: out });
      expect(reload).toHaveBeenCalledOnce();
    } finally {
      useAccount.setState({ account: null });
      vi.unstubAllGlobals();
    }
  });
  it("lets the app say it can't reach Edit when the server didn't answer, and waits for its first answer", () => {
    expect(accountGate(null, false)).toBe("waiting");
    expect(accountAskAgainMs("waiting", null)).toBeNull();
    expect(accountGate(null, true)).toBe("app");
    expect(accountGate(answer({ required: false }), true)).toBe("app");
  });
});

describe("what one person left unsent on this computer", () => {
  const person = (sub: string) => ({ ...signedIn(["use"]), signed_in: true, person: { sub, email: `${sub}@b.c`, name: sub, image: null } }) as unknown as Account;
  it("keeps its old keys for whoever was here first, and never shows them to the next person", () => {
    const kept = new Map<string, string>();
    vi.stubGlobal("localStorage", { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => void kept.set(key, value) });
    vi.stubGlobal("window", { location: { reload: vi.fn() } });
    try {
      useAccount.setState({ account: person("a") });
      expect(workKey("ideas.chat-draft.1")).toBe("ideas.chat-draft.1");
      useAccount.setState({ account: person("b") });
      const theirs = workKey("ideas.chat-draft.1");
      expect(theirs).not.toBe("ideas.chat-draft.1");
      // A page that opens before its server has said who's here is still the last person's.
      useAccount.setState({ account: null });
      expect(workKey("ideas.chat-draft.1")).toBe(theirs);
      useAccount.setState({ account: person("a") });
      expect(workKey("ideas.chat-draft.1")).toBe("ideas.chat-draft.1");
    } finally {
      useAccount.setState({ account: null });
      vi.unstubAllGlobals();
    }
  });
});
