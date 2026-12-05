// Background checks paused while a part of Edit's cloud can't be reached
// (GPT 6.2 Astra's audit of four days of the team's logs, Nov 18: with the
// network or the relay down, every poller asked again on its own; JJ's Mac
// logged ~2,300 connection and timeout warnings, review polls waiting 120 s
// each, and Marc's a failed reviews query, a failed check-in and the review
// caller saying so, all in one millisecond).
//
// Each destination (the relay, which every Convex call and presigned URL goes
// through, and R2's transfers) keeps one health, told how every request to
// it went: relay.ts' `noteUnreachable`/`noteAnswered`, cloud.ts' transfers.
// After FAILURES connection failures or timeouts in a row it's down, said once.
// From then the low-priority pollers that run their round through
// `background` skip it (no request, no warning) until a probe is due: 15 s,
// doubling to 5 min, with jitter. One round at a time is let through as the
// probe. Any answer from the destination, the probe's or anyone's, ends the
// outage for every poller, said once with how long it lasted and how many
// rounds were skipped.
//
// Only background rounds are ever skipped. A person's request, an export or a
// share, an upload, a project's or a script's sync, lock renewals and
// releases, and remote support's acknowledgements never go through
// `background`: they're tried as always, failures said as always, and their
// answers count towards the health like any.

import * as accounts from "./accounts.ts";
import * as diag from "./diag.ts";
import * as events from "./events.ts";
import { isTemporary } from "./effect/service.ts";

export type Destination = "relay" | "r2";

const NAMES: Record<Destination, string> = { relay: "Edit's relay", r2: "R2" };

/** What tests change. */
export const timing = {
  /** Connection failures or timeouts in a row that make an outage. */
  failures: 3,
  /** The first probe's wait, doubled after each failed probe, up to `maxMs`. */
  firstMs: 15_000,
  maxMs: 5 * 60_000,
  /** Each wait is ± this share of itself, so Macs that went down together don't probe together. */
  jitter: 0.2,
  now: (): number => Date.now(),
  random: (): number => Math.random(),
};

interface Health {
  /** Connection failures or timeouts in a row. */
  inRow: number;
  /** Requests that said how they went (any outcome): tells a probe that reached the destination from one that didn't. */
  outcomes: number;
  /** When the outage began; null while it answers. */
  since: number | null;
  wait: number;
  probeAt: number;
  probing: boolean;
  skipped: number;
}

const healths = new Map<Destination, Health>();

function of(destination: Destination): Health {
  let health = healths.get(destination);
  if (health === undefined) {
    health = { inRow: 0, outcomes: 0, since: null, wait: timing.firstMs, probeAt: 0, probing: false, skipped: 0 };
    healths.set(destination, health);
  }
  return health;
}

const jittered = (ms: number): number => Math.round(ms * (1 - timing.jitter + 2 * timing.jitter * timing.random()));

/** A request to `destination` couldn't reach it (no network, refused, timed out); `said` is why. */
export function failed(destination: Destination, said: string): void {
  const health = of(destination);
  health.outcomes += 1;
  health.inRow += 1;
  if (health.since !== null || health.inRow < timing.failures) return;
  const now = timing.now();
  Object.assign(health, { since: now, wait: timing.firstMs, probeAt: now + jittered(timing.firstMs), probing: false, skipped: 0 });
  diag.warn("cloud", `${NAMES[destination]} unreachable: background checks paused (${diag.scrub(said).slice(0, 300)})`);
  events.publish("cloud", `${NAMES[destination]} unreachable: ${diag.scrub(said).slice(0, 200)}`, { severity: "warn", data: { destination } });
  lookUntilBack(destination);
}

/**
 * While a destination is down it's asked every few seconds whether it answers yet (`lookers`: relay.ts gives the
 * relay's: one small request, any answer counts), so the outage ends within seconds of the line coming back and the
 * work waiting on it goes then. Until Nov 21 an outage ended only when some request of Edit's own happened to get
 * through: a background round (probing every 15 s, doubling to 5 minutes) or the waiting work's own next try, up to
 * half an hour on. On Sphe's MacBook Air an import waiting on a dropped line went 28 s after the line was back, at
 * its own next try, where it should have gone at once; with its wait at 30 minutes that's 30 minutes. A Mac that is
 * simply offline makes one request every few seconds that fails at once: nothing else, and nothing said.
 */
export const lookers: Partial<Record<Destination, () => Promise<unknown>>> = {};
export const look = { everyMs: 3_000 };
const looking = new Map<Destination, ReturnType<typeof setInterval>>();

function lookUntilBack(destination: Destination): void {
  if (looking.has(destination) || lookers[destination] === undefined) return;
  let asking = false;
  const timer = setInterval(() => {
    if (of(destination).since === null) {
      clearInterval(timer);
      looking.delete(destination);
      return;
    }
    if (asking) return;
    asking = true;
    // Its outcome is told by the request itself (`answered`, `failed`), as every request's is.
    void Promise.resolve()
      .then(() => lookers[destination]?.())
      .catch(() => undefined)
      .finally(() => (asking = false));
  }, look.everyMs);
  timer.unref?.();
  looking.set(destination, timer);
}

/** Told as an outage ends (`answered`): the work waiting on it is woken at once (serve.ts), not at its next try. */
const backs = new Set<(destination: Destination) => void>();
export function onBack(listener: (destination: Destination) => void): () => void {
  backs.add(listener);
  return () => void backs.delete(listener);
}

/** `destination` answered a request (any status): an outage is over, for everyone. */
export function answered(destination: Destination): void {
  const health = of(destination);
  health.outcomes += 1;
  health.inRow = 0;
  if (health.since === null) return;
  const lasted = diag.human(timing.now() - health.since);
  diag.info("cloud", `${NAMES[destination]} reachable again after ${lasted}: background checks resumed (${health.skipped} skipped meanwhile)`);
  events.publish("cloud", `${NAMES[destination]} reachable again after ${lasted}`, { data: { destination } });
  Object.assign(health, { since: null, probing: false, skipped: 0 });
  for (const listener of backs) {
    try {
      listener(destination);
    } catch (error) {
      diag.warn("cloud", diag.messageOf(error));
    }
  }
}

/** Whether `destination` is in an outage now. */
export function down(destination: Destination): boolean {
  return of(destination).since !== null;
}

/**
 * Whether `error` is a request that couldn't get through while one of
 * `destinations` (any, by default) is down: said once by the outage, so the
 * caller says nothing, and a round going through several stops there.
 */
export function quiet(error: unknown, destinations: readonly Destination[] = ["relay", "r2"]): boolean {
  return destinations.some(down) && (isTemporary(error) || offline(error));
}

/** Script mode's cloud says the connection failed its own way (writer/cloud.ts' `Problem`, `offline`). */
function offline(error: unknown): boolean {
  return typeof error === "object" && error !== null && (error as { offline?: unknown }).offline === true;
}

/**
 * One round of a low-priority poller that reaches `to`: run as always while
 * they answer; while one is down, skipped (undefined) unless a probe is due
 * and none is going, when this round is the probe. A round failing because a
 * destination is down is quiet (undefined); any other failure is thrown, for
 * the caller to say as before. Never for foreground or data-protecting work.
 */
export async function background<T>(to: Destination | readonly Destination[], run: () => Promise<T>): Promise<T | undefined> {
  const destinations: readonly Destination[] = typeof to === "string" ? [to] : to;
  const out = destinations.filter(down);
  if (out.some((one) => of(one).probing || timing.now() < of(one).probeAt)) {
    for (const one of out) of(one).skipped += 1;
    return undefined;
  }
  const before = out.map((one) => of(one).outcomes);
  for (const one of out) of(one).probing = true;
  try {
    return await run();
  } catch (error) {
    if (quiet(error, destinations)) return undefined;
    throw error;
  } finally {
    out.forEach((one, at) => {
      const health = of(one);
      // Answered meanwhile (a new outage since has its own probe), or nothing of the round reached it: the next round probes.
      if (!health.probing) return;
      health.probing = false;
      if (health.since === null || health.outcomes === before[at]) return;
      health.wait = Math.min(health.wait * 2, timing.maxMs);
      health.probeAt = timing.now() + jittered(health.wait);
    });
  }
}

/**
 * Whether Edit's cloud is visibly out now: the sign-in can't be had (being renewed, or a renewal failing: accounts.ts),
 * or the relay or R2 is in an outage. Work that failed for a passing reason then waits for it (`cloudBack`) rather
 * than trying again into it (Dec 5: a voice-over's 36 takes all failed at once while the sign-in couldn't be renewed).
 */
export function cloudOut(): boolean {
  return accounts.renewalUnderWay() || down("relay") || down("r2");
}

/** How often `cloudBack` looks again by itself, beside being told (a renewal that works says nothing to a token still held). */
export const backLook = { everyMs: 15_000 };

/**
 * Waits until Edit's cloud is back (`cloudOut` false), at most `boundMs`: woken as the relay or R2 answers again
 * (`onBack`) or the sign-in changes, else it looks every `backLook.everyMs`. Whether it's back.
 */
export async function cloudBack(boundMs: number): Promise<boolean> {
  const until = timing.now() + boundMs;
  while (cloudOut()) {
    const left = until - timing.now();
    if (left <= 0) return false;
    await new Promise<void>((resolve) => {
      let offBack = (): void => undefined;
      let offSession = (): void => undefined;
      const done = (): void => {
        clearTimeout(timer);
        offBack();
        offSession();
        resolve();
      };
      // Ended by whichever comes first: the cloud said back, a sign-in change, the next look, or the bound.
      const timer = setTimeout(done, Math.min(left, backLook.everyMs));
      offBack = onBack(done);
      offSession = accounts.onSessionChange(done);
    });
  }
  return true;
}

/** Tests: every destination answering, nothing counted. */
export function forgetForTests(): void {
  for (const timer of looking.values()) clearInterval(timer);
  looking.clear();
  healths.clear();
}
