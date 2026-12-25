// Who's signed in to Edit (accounts.spheceo.com; the server keeps the sign-in): the menu's
// "Signed in as …" and Sign out, and the sign-in card on the home screen.

import { create } from "zustand";

import { discardFiles } from "./chatFiles";
import { early } from "./early";
import { keepFor } from "./kept";
import { readSetting, writeSetting } from "./storage";
import { hosted, selected } from "./devices";

export interface Account {
  hosted?: boolean;
  signed_in: boolean;
  /** The server is still restoring the sign-in it kept (at its start): signed in or not isn't known yet. */
  restoring?: boolean;
  /** The accounts site answers: `false` only once a look found it can't be reached (the server looks again by itself every few seconds then), `null` until a look has answered (nothing is claimed). */
  available: boolean | null;
  /** `sub`: their stable id from the sign-in (what a project's `created_by.sub` names). */
  person: { sub?: string; email: string; name: string; image: string | null } | null;
  perms: string[];
  admin: boolean;
  signing_in: boolean;
  /** A device sign-in waiting: the code to type at the accounts site's /device page. */
  device: { user_code: string; verification_uri: string; verification_uri_complete: string | null; expires_in: number } | null;
  /** Signing in is needed to use Edit (not with EDIT_RELAY_TOKEN, for tests and local relays). */
  required: boolean;
  problem: string | null;
  accounts: string;
}

const everything = (account: Account | null) => account === null || account.person === null || account.admin;

/** Whether the account has a channel grant, including access by label. */
export const givenChannels = (account: Account | null): boolean => account !== null && account.person !== null && account.perms.some((perm) => perm.startsWith("channel."));

/** Whether the person makes videos at all: a style's edits, subtitled videos, or a channel's edits (`givenChannels`). */
export const makesVideos = (account: Account | null): boolean => everything(account) || givenChannels(account) || account!.perms.some((perm) => perm.startsWith("edit.") || perm === "video.subtitles");

/** Whether they write scripts: Script mode's `scripts.*`, or a channel's (`givenChannels`). */
export const writesScripts = (account: Account | null): boolean => everything(account) || givenChannels(account) || account!.perms.some((perm) => perm.startsWith("scripts."));

export const useAccount = create<{ account: Account | null; waiting: boolean }>(() => ({ account: null, waiting: false }));

/** Whose the plain keys on this computer are: the first person seen here, so nobody's own drafts moved or went. */
const FIRST = "edit.work.first";
/** Who was here last, for a page whose server hasn't said yet. */
const LAST = "edit.work.last";

/** A remote file path or unfinished draft belongs to this person on this computer, never to who signs in next. */
export function workKey(key: string): string {
  if (selected === null) {
    const { account } = useAccount.getState();
    const id = account === null || account.restoring === true ? readSetting(LAST) : idOf(account);
    if (id === null) return key;
    const first = readSetting(FIRST);
    if (first === null) writeSetting(FIRST, id);
    return first === null || first === id ? key : JSON.stringify(["here", id, key]);
  }
  const person = useAccount.getState().account?.person;
  return JSON.stringify([selected, person?.sub ?? person?.email, key]);
}

/** Who's signed in and what they may do, as one string: another means another account's view. */
export function whoOf(account: Account): string {
  if (account.person === null) return "nobody";
  return [account.person.sub || account.person.email, account.admin ? "admin" : "", ...[...account.perms].sort()].join("|");
}

/** Still being restored, by a server that can't say yet whose it was (it knows from the last time it ran). */
const unknown = (account: Account) => account.restoring === true && account.person === null;

const idOf = ({ person }: Account) => person?.sub || person?.email || null;

// Another account signed in on this Mac (or new kinds given): the page starts
// over, so it shows only what this account may see, nothing kept from the last.
useAccount.subscribe((state, previous) => {
  // The server started again and doesn't know yet who's signed in: nobody's changed until it does.
  if (state.account === null || state.account === previous.account || unknown(state.account)) return;
  const id = idOf(state.account);
  if (id !== null) writeSetting(LAST, id);
  const changed = keepFor(JSON.stringify([whoOf(state.account), selected]));
  // Another person: what the last one attached and hasn't sent goes, never sent as this one. The same person's
  // new permissions leave it to the leave warning.
  if (changed && previous.account && idOf(state.account) !== idOf(previous.account)) discardFiles();
  // No workspace is mounted on the website's sign-in screen. Reloading on approval
  // would discard the first directory request and race the sign-in poll in WebKit.
  if (changed && previous.account && (!state.account.hosted || previous.account.signed_in)) window.location.reload();
});

/**
 * What the app shows for who's signed in: Edit's loader while that isn't known (the page's first ask on its way, or the
 * server still restoring its kept sign-in and not knowing whose), the sign-in screen only once the server says it has none, else the app.
 * The M1 trial, Nov 22: a page loaded in the seconds a cold start took to restore it stayed on "Sign in to Edit".
 */
export function accountGate(account: Account | null, loaded: boolean): "waiting" | "sign-in" | "app" {
  if (account === null) return loaded ? "app" : "waiting";
  if (unknown(account)) return "waiting";
  return account.signed_in || !account.required ? "app" : "sign-in";
}

/**
 * How soon the gate asks the server again (ms): soon while it restores, every few seconds on the sign-in screen (a
 * sign-in that lands by itself, a renewal that comes good, the accounts site answering again), else never in the app.
 */
export function accountAskAgainMs(gate: ReturnType<typeof accountGate>, account: Account | null): number | null {
  if (gate === "sign-in") return 2000;
  return account?.restoring === true ? 500 : null;
}

export async function loadAccount(): Promise<Account | null> {
  const previous = useAccount.getState().account;
  try {
    const response = await early("/api/account", () => fetch("/api/account", { signal: AbortSignal.timeout(15_000) }));
    if (!response.ok) return null;
    const account = (await response.json()) as Account;
    // The user may have started a new code or signed out while this poll was in flight.
    const current = useAccount.getState().account;
    if (current !== previous) return current;
    useAccount.setState({ account });
    return account;
  } catch {
    return null;
  }
}

/** Asks the server to look at the accounts site now (the browser saw the network come back), then shows what it found. */
export async function checkAccountsSite(): Promise<void> {
  try {
    const response = await fetch("/api/account/check", { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
    if (response.ok) useAccount.setState({ account: (await response.json()) as Account });
  } catch {
    // The server didn't answer: the gate's own asks show that.
  }
}

/**
 * Signs in with Google. On the computer running Edit that's in its browser, and this waits for it to come back; the
 * website and an Edit opened over the tailnet go there themselves and come back signed in, to the page they were on.
 */
export async function signIn(): Promise<void> {
  useAccount.setState({ waiting: true });
  try {
    const back = window.location.pathname + window.location.search;
    const response = await fetch("/api/account/sign-in", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ back }), signal: AbortSignal.timeout(15_000) });
    const answer = (await response.json()) as { url?: string; error?: string };
    if (!response.ok || !answer.url) throw new Error(answer.error);
    if (onThisMac()) await waitForSignIn();
    else window.location.assign(answer.url);
  } catch (error) {
    const said = error instanceof Error && error.name === "Error" ? error.message : "";
    useAccount.setState(({ account }) => ({ account: account && { ...account, problem: said || "Couldn't start signing in. Try again." } }));
  } finally {
    useAccount.setState({ waiting: false });
  }
}

/** Waits (up to ten minutes) for a sign-in started elsewhere (the browser, a code) to land. */
async function waitForSignIn(): Promise<void> {
  const started = Date.now();
  while (Date.now() - started < 10 * 60_000) {
    await new Promise((resolve) => setTimeout(resolve, 1500));
    const account = await loadAccount();
    if (account === null) continue;
    if (account.signed_in || (!account.signing_in && account.problem !== null)) return;
  }
}

/** Signs in with a code typed at the accounts site (this Edit used over Tailscale, or no browser here). */
export async function signInWithCode(): Promise<void> {
  useAccount.setState({ waiting: true });
  try {
    const response = await fetch("/api/account/device", { method: "POST", headers: { "content-type": "application/json" }, body: "{}", signal: AbortSignal.timeout(15_000) });
    const answer = (await response.json()) as Account & { error?: string };
    if (!response.ok) {
      useAccount.setState((state) => ({ account: state.account === null ? null : { ...state.account, problem: answer.error ?? "Couldn't start signing in." } }));
      return;
    }
    useAccount.setState({ account: answer });
    // The web gate already polls for approval, including after a tab reload.
    if (!answer.hosted) await waitForSignIn();
  } catch {
    useAccount.setState(({ account }) => ({ account: account && { ...account, problem: "Couldn't start signing in. Try again." } }));
  } finally {
    useAccount.setState({ waiting: false });
  }
}

/** Whether this page is on the Mac running Edit (the browser's sign-in can come back here) or another device. */
export function onThisMac(): boolean {
  return ["127.0.0.1", "localhost", "edit.localhost", "[::1]", "::1"].includes(window.location.hostname);
}

/** Whether Google can bring the sign-in back to this page's address: accounts knows these (its `EDIT_REDIRECTS`). Any other signs in with a code. */
export function googleComesBack(): boolean {
  return onThisMac() || hosted || (window.location.protocol === "https:" && window.location.hostname.endsWith(".tail863066.ts.net"));
}

// A browser can have a different machine open in every tab, but they share the one sign-in.
// Reloading closes each live connection and drops its in-memory project on sign-out.
const session = hosted && typeof BroadcastChannel === "function" ? new BroadcastChannel("edit-web-session") : null;
if (session) session.onmessage = () => {
  discardFiles();
  window.location.replace("/");
};

export async function signOut(): Promise<void> {
  const response = await fetch("/api/account/sign-out", { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
  if (response.ok) {
    session?.postMessage("signed-out");
    discardFiles();
    if (selected !== null) window.location.replace("/");
    else useAccount.setState({ account: (await response.json()) as Account });
  }
}

