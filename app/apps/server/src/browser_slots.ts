// The machine-wide budget for browser trees Edit starts (#94): effect looks
// and renders, maps, thumbnails, research and evidence pages each kept a cap
// of their own, so together they could still pile up dozens of Chrome and
// WebKit processes. Every headless browser tree now takes one lease here
// first. A lease ends only as that browser's own process ends, so a crashed
// or orphaned child can never keep the budget.
//
// The budget follows the machine, not a feature's wishes: each browser tree
// is a browser process plus renderer, GPU, network and utility children.
// Two on an 8 GB laptop, four on a 16 GB machine, six on a 32 GB workstation,
// eight at most; cores bound it the same way. Extras wait, and the wait says
// which browsers it ends behind.
//
// Two things kept that wait from being for ever (Dec 9: a 2-browser Mac, CI's,
// sat an hour): a render's pages past its first are spares, opened only on a
// free lease (`tryBrowser`), so a render never waits on its own pages; and a
// wait asks whoever keeps idle browsers warm (`whenWaited`: effects' looks,
// kept five minutes) to close them now, so their leases come back.

import * as os from "node:os";

import * as trace from "./trace.ts";

/** One browser tree's lease. `release` is idempotent; callers normally attach it to the browser process (`watchBrowser`). */
export interface BrowserLease {
  readonly what: string;
  readonly since: number;
  release(): void;
}

/** The most browser trees this machine runs at once, by its memory and cores. */
export function browserBudget(cores = os.cpus().length, memoryBytes = os.totalmem()): number {
  const gb = 2 ** 30;
  const byMemory = memoryBytes < 12 * gb ? 2 : memoryBytes < 24 * gb ? 4 : memoryBytes < 48 * gb ? 6 : 8;
  const byCores = cores <= 8 ? 2 : cores <= 16 ? 4 : cores <= 32 ? 6 : 8;
  return Math.max(2, Math.min(8, byMemory, byCores));
}

interface Waiting {
  what: string;
  since: number;
  grant: (lease: BrowserLease) => void;
}

const active = new Map<number, { what: string; since: number }>();
const waiting: Waiting[] = [];
let nextId = 0;
let budgetHook = browserBudget;
let nowHook = () => Date.now();
const reclaimers: (() => void)[] = [];

/** `close` closes idle browsers its owner keeps warm; called whenever something has to wait for a lease. */
export function whenWaited(close: () => void): void {
  reclaimers.push(close);
}

function reclaim(): void {
  for (const close of reclaimers) {
    try {
      close();
    } catch {
      // One owner's trouble doesn't keep another's browsers.
    }
  }
}

function capacity(): number {
  return Math.max(1, budgetHook());
}

function words(): string {
  const labels = [...active.values()].slice(0, 3).map((one) => one.what);
  const more = active.size > labels.length ? `, and ${active.size - labels.length} more` : "";
  return `${active.size} of ${capacity()} in use${active.size === 0 ? "" : `: ${labels.join(", ")}${more}`}`;
}

function makeLease(what: string): BrowserLease {
  const id = ++nextId;
  active.set(id, { what, since: nowHook() });
  let released = false;
  return {
    what,
    since: nowHook(),
    release() {
      if (released) return;
      released = true;
      active.delete(id);
      pump();
    },
  };
}

function pump(): void {
  while (active.size < capacity() && waiting.length > 0) {
    const next = waiting.shift()!;
    next.grant(makeLease(next.what));
  }
}

/** What the machine-wide browser budget holds now (tests, diagnostics). */
export function browserUse(): { budget: number; active: { what: string; since: number }[]; waiting: { what: string; since: number }[] } {
  return { budget: capacity(), active: [...active.values()], waiting: waiting.map((one) => ({ what: one.what, since: one.since })) };
}

/**
 * A lease for one browser tree. When the budget is full this answers as one of the browsers named in the wait ends;
 * nothing else ends it. FIFO keeps an evidence page or thumbnail from overtaking a render's first page indefinitely.
 */
export function takeBrowser(what: string): Promise<BrowserLease> {
  if (active.size < capacity() && waiting.length === 0) return Promise.resolve(makeLease(what));
  return trace.wait(`the machine's browser budget (${words()}); it starts as one of those browsers ends`, () =>
    new Promise<BrowserLease>((grant) => {
      waiting.push({ what, since: nowHook(), grant });
      reclaim();
    }),
  );
}

/** A lease only when one is free now (a render's optional extra page): null otherwise. */
export function tryBrowser(what: string): BrowserLease | null {
  if (active.size >= capacity() || waiting.length > 0) return null;
  return makeLease(what);
}

/** Gives `lease` back when `child` exits, however it exits. */
export function watchBrowser(child: { exited: Promise<unknown> }, lease: BrowserLease): void {
  void child.exited.finally(() => lease.release()).catch(() => {});
}

/** Test seam: clears every lease and waiter and replaces the machine size/clock. */
export function resetBrowserSlots(hooks: { budget?: () => number; now?: () => number } = {}): void {
  active.clear();
  waiting.length = 0;
  budgetHook = hooks.budget ?? browserBudget;
  nowHook = hooks.now ?? (() => Date.now());
}
