// Cloud projects: with cloud on (a relay token: built into releases, so
// always), projects are kept in Convex (Edit's `edit:` functions, through the
// relay: `cloud.ts`), so a teammate can open one on their Mac and carry on
// where someone else stopped. One machine edits a project at a time: it holds
// the project's lock, a two-minute lease renewed every 15 s, and every write
// to a cloud project goes through `Cloud.mayWrite` (the store's commit), which
// refuses one another machine holds. The lock follows presence (sync_core.ts,
// Nov 8 audit item C): it's held while an editor has the project open here
// (its heartbeat), an agent turn or a script import runs on it here, or a
// write was just made here with nobody looking (LINGER); it goes when the
// editor closes, Edit quits, or the heartbeat stops (VIEWER_TTL). Until Nov 8
// it went after a minute without a write even with the editor open, and the
// next keystroke waited on the network to take it again (and could be
// refused). Another machine takes it only by Take over, and this one hears so
// within a renewal: its agent turn stops there and then.
//
// What this machine knows lives in the data folder: `cloud.json` (the
// setting: the holder label) and
// `cloud/projects.json` (per cloud project: the cloud rev its copy is based
// on, whether it has changes not pushed yet, and its lock token). A
// background loop (`start`) pushes changes ~2 s after the last one (the JSON
// uploaded, then `commitProject` with the base rev), renews and releases
// locks, retries with backoff while offline, and watches a project someone
// else holds so the editor refreshes when they let go. The editor and the
// agent never wait on the network to save: saves land on disk and are queued.
//
// Locks: Unknown (not asked this session; the first write asks), Provisional
// (a new project, or the cloud couldn't be reached: edits are allowed and
// pushed once the lock is ours), Held, Elsewhere (read-only). Losing the lock
// with unpushed changes (renewing says someone took over, a commit is
// refused) or a commit refused as a `conflict` keeps this machine's version
// in the project's history (`projects/history/<id>/`) and takes the cloud's:
// nothing is lost, and nothing new shows on Home (until Nov 15 it became a
// "(conflicted copy)" project of its own, which nobody understood). A push is
// written down before it's sent (`Saved.attempt`), so one whose answer was
// lost (a timeout, Edit quitting) is known as this machine's own on the next
// look and never counts as a conflict.
//
// Open only to look, nothing changes (Dec 2, #43: kenobi opened 1986 Female
// Felons, finished on another computer, to read it; within a minute it had
// written 11 revisions by "Edit (cloud)" and "Edit (effects)", swapped five
// graphics for clear stills, queued their renders, 2,327 frames the longest,
// and still held the lock after the close for "Edit's own work"). Holding the
// lock because the editor has it open isn't working on it: Edit's own work on
// a cloud project (a `background` write: a render placed, a stand-in, a key
// rewritten, a backfill's cloud key, footage cleaned; and with it the renders
// and passes that end in one) goes only once someone works on it here, which
// is `Entry.worked`: a change of a person's or an agent's landed here (not
// Edit's own upkeep: store.ts `update`'s `background` or `upkeep`, said by
// whoever saves it), or something asked here waits on Edit's own
// work (`asked`: an export or a look waiting on its graphics), or an agent
// turn or a script import runs on it here. It holds until the lock goes, and
// a restart keeps it while the lock is held. A project made here is worked on
// from the start. The editor closing on a project nobody worked on lets the
// lock go at once, as nothing of Edit's own was started to keep it. An export
// asked here with no window open (`edit export`, a review link) takes the lock
// nobody holds, as a change would, and keeps it while it waits on its renders
// (`askedHere`, Dec 4): never another computer's.
//
// Rust ran the network calls on blocking threads; here they're awaited. The
// store's `mayWrite` is async, so the store re-checks the rev after it.

import * as accounts from "./accounts.ts";
import * as fs from "node:fs";

import { Effect, Schedule } from "effect";

import type { App } from "./app.ts";
import * as cloud from "./cloud.ts";
import { ConvexFailure } from "./cloud.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import { inArea, runtime } from "./effect/runtime.ts";
import * as chatSync from "./chat_sync.ts";
import * as researchCloud from "./research_cloud.ts";
import * as teachingDraft from "./teaching_draft.ts";
import { readState as readStateFile } from "./files.ts";
import { markOpened } from "./opened.ts";
import { crashed, isBug } from "./guard.ts";
import { ApiError } from "./http/errors.ts";
import { badShape, readJson, type RouteContext, type Router } from "./http/router.ts";
import { type Creator, type Project, STYLES } from "./model.ts";
import { isFile, join } from "./paths.ts";
import { duration } from "./project.ts";
import * as relay from "./relay.ts";
import { byteLength, serdeParse, takeChars } from "./rust.ts";
import { stableStringify } from "./stable.ts";
import * as kinds from "./kinds.ts";
import { isSubtitled, NotHeldHere, nowMs, shapeOf, validId, type Background, type CloudHook, type Store } from "./store.ts";
import * as busy from "./busy.ts";
import * as trace from "./trace.ts";
import { RELEASE } from "./version.ts";
import * as os from "node:os";
import * as nodePath from "node:path";
import { afterLost, type Attempt, bodyHash, displayName, holderFor, isOwnSave, keepsLock, nextAttempt, TIMING } from "./sync_core.ts";

export { afterLost, isOwnSave, nextAttempt } from "./sync_core.ts";

const { DEBOUNCE, RENEW_EVERY, RENEW_RETRY, LEASE, VIEWER_TTL, LINGER, CHECK_EVERY } = TIMING;
/** Retries after a failure wait 5 s, 10 s, 20 s… up to this. */
export const BACKOFF_MAX = 60_000;
/** Seconds a lock or status call may take; bodies get longer. */
const QUICK = TIMING.QUICK / 1000;
const SLOW = TIMING.SLOW / 1000;
/** Seconds a lock renewal may take (sync_core.ts `RENEW_CALL`). */
const RENEW_CALL = TIMING.RENEW_CALL / 1000;

export const SETTINGS = "cloud.json";
export const STATE_DIR = "cloud";
export const STATE = "projects.json";

/** The clock entries run on (Rust's Instant): milliseconds, monotonic. */
export function now(): number {
  return performance.now();
}

/** This Mac's cloud setting, in `<home>/cloud.json` (a token saved there before sign-in is ignored). */
export interface Settings {
  /** How teammates see this machine ("<holder> is editing"). */
  holder?: string;
}

/** What's kept on disk per cloud project. */
export interface Saved {
  /** The cloud rev this machine's copy is (or is based on); 0 before the first push. */
  rev: number;
  /** Changes made here that aren't in the cloud yet. */
  dirty: boolean;
  /** This machine's lock, when it holds it. */
  token?: string;
  /** The push sent last and not yet answered, written down before it went (`ownSave`). */
  attempt?: Attempt;
  /**
   * Someone worked on it here since this machine took its lock (`Entry.worked`): kept across a restart while the lock
   * is, so Edit's own work a turn left (its renders) still lands after one. Written beside every lock held (false too):
   * a lock kept by a build from before Dec 2 has none, and is read as worked on (`readSaved`).
   */
  worked?: boolean;
}

/** Who may edit a cloud project, as far as this machine knows. */
export type Lock =
  /** Not asked yet: the first write (or opening it) asks. */
  | { kind: "unknown" }
  /** Edits allowed before the lock is ours: a project just made here, or the cloud couldn't be reached. */
  | { kind: "provisional" }
  /** This machine's. */
  | { kind: "held" }
  /** Someone else is editing: read-only here. */
  | { kind: "elsewhere"; holder: string };

/** The next network job for a project (named as Rust's Debug names them, for the log). */
export type Step =
  /** Take the cloud's version. */
  | "Pull"
  /** Fetch the footage a pulled project needs (`cloud_media.ensureLocal`). */
  | "Media"
  | "Acquire"
  | "Push"
  | "Renew"
  | "Release"
  /** See whether whoever holds it has let go. */
  | "Check";

/** What `Cloud.mayWrite` does with a write. */
export type Permission = { kind: "allow" } | { kind: "refuse"; why: string } | { kind: "ask" };

export function readOnly(holder: string): string {
  if (holder === GUARDED) return "This Edit is a test build talking to the team's cloud, so the team's projects are read-only here.";
  return `${displayName(holder)} is editing this project, so it's read-only here until they close it (or you take over in the editor).`;
}

// ---------------------------------------------------------------------------
// A test Edit and the team's projects
//
// Nov 17: a server built from main on kenobi, in a home of its own, opened
// the team's Cops Found 3 Bodies against prod to test a dialog, took its lock
// as any editor does, and pushed 16 revisions: six effects drawn again and
// five swapped for clear stills nobody could see past. So a build that isn't
// a release, or a release in a data folder that isn't `~/.edit`, talking to
// the team's relay, opens the team's projects read-only: their lock is never
// asked for (`acquire` answers as if it were held) and nothing is committed
// over them (`push`). What it makes itself (a project the cloud doesn't have
// yet, or last saved by this very holder) it may still edit: an agent's
// hidden test projects. `EDIT_PROD_LOCKS=1` lets it, on purpose.

/** Who a guarded Edit is told holds a team project. */
export const GUARDED = "A test build of Edit";

/** Whether this Edit keeps off the team's projects (see above); `env` and `release` for tests. */
export function guardsTeamProjects(env: Record<string, string | undefined> = process.env, release = RELEASE): boolean {
  if (env.EDIT_PROD_LOCKS === "1") return false;
  if ((env.EDIT_RELAY_URL ?? relay.DEFAULT_RELAY) !== relay.DEFAULT_RELAY) return false;
  const home = env.EDIT_HOME;
  const testHome = home !== undefined && home !== "" && nodePath.resolve(home) !== nodePath.join(os.homedir(), ".edit");
  return !release || testHome;
}

/** A team project's cloud copy, as a guarded Edit sees it: one it may not write (someone else's last save). */
async function teamsProject(id: string, holder: string): Promise<boolean> {
  const meta = await remote.get(id);
  return meta !== null && meta.updatedBy !== holder;
}

/** Who holds the project, from a write refused with `readOnly`'s words; null for any other refusal. */
export function heldBy(message: string): string | null {
  const found = / is editing this project, so it's read-only here/u.exec(message);
  return found === null ? null : message.slice(0, found.index).trim() || null;
}

/** Something to tell the user about a project. */
export type Note = { kind: "error"; message: string };

/** Whether an error is the relay refusing the sign-in ("Sign in to Edit … (401)"). */
export function signInRefused(message: string): boolean {
  return /\(401\)\s*$/u.test(message) || message.includes("Sign in to Edit");
}

const since = (now: number, at: number) => Math.max(now - at, 0);

/** A cloud project's state on this machine. */
export class Entry {
  saved: Saved;
  lock: Lock;
  /** The network job running for it. */
  busy: Step | null = null;
  /** A lease renewal running beside a long step (`keepAliveDue`). */
  renewing = false;
  /** Counts local writes, so a push knows whether more came in meanwhile. */
  edits = 0;
  changedAt: number | null = null;
  renewedAt: number | null = null;
  checkedAt: number | null = null;
  retryAt: number | null = null;
  failures = 0;
  /** A failed renewal's own next try, and the renewals failed in a row (#96: never behind a failed push's `retryAt`). */
  renewRetryAt: number | null = null;
  renewFailures = 0;
  offline = false;
  /** Whether this machine's own lock just lapsed (`forgetLock`) and hasn't been taken by anyone else since. */
  lapsed = false;
  /** The editor closed it: push now and let go. */
  closing = false;
  /**
   * Something asked here waits on Edit's own work for it (`Cloud.asked`) while its lock isn't held here yet: worked on
   * once the lock is taken (`acquired`), never written down before then, so an export of a project nobody holds doesn't
   * leave it worked on for a later look to find (the Dec 2 review).
   */
  asking = false;
  wantPull = false;
  wantMedia = false;
  /** UI clients with it open, and when they last said so. */
  viewers = new Map<string, number>();
  note: Note | null = null;
  /**
   * Media the project uses that are neither on this machine nor in the cloud
   * (`cloud_media.ensureLocal`), said in a sentence naming them.
   */
  missing: string | null = null;

  constructor(saved: Saved) {
    this.saved = { ...saved };
    // A token from before a restart is renewed straight away (and if it has
    // gone, taken again: the same holder may).
    this.lock = saved.token !== undefined ? { kind: "held" } : { kind: "unknown" };
  }

  /** A project made here (or moved to the cloud): pushed as rev 1, and worked on here from the start. */
  static fresh(): Entry {
    const entry = new Entry({ rev: 0, dirty: true, worked: true });
    entry.lock = { kind: "provisional" };
    return entry;
  }

  /** Whether someone worked on it here since this machine took its lock: a person's or an agent's change, or an export here waiting on its graphics. */
  get worked(): boolean {
    return this.saved.worked === true;
  }

  /** Someone works on it here (see `worked`); whether that's new. */
  workedOn(): boolean {
    if (this.saved.worked === true) return false;
    this.saved.worked = true;
    return true;
  }

  watched(now: number): boolean {
    for (const seen of this.viewers.values()) if (since(now, seen) < VIEWER_TTL) return true;
    return false;
  }

  /** A write landed here within LINGER (with nobody looking, it keeps the lock that long). */
  lingering(now: number): boolean {
    return this.changedAt !== null && since(now, this.changedAt) < LINGER;
  }

  /** Whether this machine may write it as far as it knows now (the page's `writable`, `permission`): not while someone else holds it, and paused while its own lease may have lapsed. */
  writable(): boolean {
    return this.lock.kind !== "elsewhere" && this.writePaused(now()) === null;
  }

  /**
   * Why a write waits while this machine's held lock may no longer be safe, or null while the lease is clearly alive
   * (#96). The lease is LEASE, but its margin is kept back for a renewal already in flight and clock skew: once that much
   * has gone by unrenewed, writing on would risk a save another computer's lock overtakes. The refusal is retryable, and
   * `succeeded` clears it the moment a renewal gets through.
   */
  writePaused(at: number): string | null {
    const unrenewed = this.unrenewedFor(at);
    if (unrenewed === null || unrenewed < LEASE - TIMING.QUICK) return null;
    return `this project's cloud lock hasn't been renewed for ${Math.round(unrenewed / 1000)} s, so its lease may have lapsed and another computer could be editing it; try again in a moment (writing resumes by itself when a renewal gets through)`;
  }

  /**
   * What to do next, if anything (the state machine's one decision). `working`: an agent turn or a script import runs
   * on it here. `keeping`: Edit's own work on it here (an effect's render), which keeps a lock
   * this machine holds while it lands but never takes one (Dec 1, #35: kenobi's renders left from before a restart took
   * SMART Cops from mandalorian, which was exporting it, with nobody on kenobi working on it).
   */
  step(now: number, working = false, keeping = false): Step | null {
    if (this.busy !== null) return null;
    const watched = this.watched(now);
    const presence = { watched, working: working || (keeping && this.lock.kind === "held"), lingering: this.lingering(now), closing: this.closing };
    // Nobody here any more (closed, the heartbeat gone, nothing running): let go.
    const lettingGo = this.lock.kind === "held" && !this.saved.dirty && !keepsLock(presence);
    // A held lock's renewal goes first, and never waits out a failed push's backoff (Dec 4, #96: with two projects held
    // and their exports uploading, `uploadUrl` timed out and the renewals waited behind the pushes' retries while the
    // two-minute lease ran down). It has its own short retry (`renewRetryAt`).
    if (this.lock.kind === "held" && !lettingGo && this.renewDue(now)) return "Renew";
    if (this.retryAt !== null && now < this.retryAt) return null;
    if (this.wantPull) return "Pull";
    if (this.wantMedia) return "Media";
    switch (this.lock.kind) {
      case "held": {
        const settled = this.closing || this.changedAt === null || since(now, this.changedAt) >= DEBOUNCE;
        if (this.saved.dirty && settled) return "Push";
        if (lettingGo) return "Release";
        return null;
      }
      // Open here, worked on here, or changes waiting: take it. Someone
      // else's is only looked at (`elsewhere`); a write asks for itself
      // (`Cloud.mayWrite`).
      case "unknown":
      case "provisional": {
        if (this.saved.dirty || working || this.asking || (watched && !this.closing)) return "Acquire";
        return null;
      }
      case "elsewhere": {
        const due = this.checkedAt === null || since(now, this.checkedAt) >= CHECK_EVERY;
        return watched && due ? "Check" : null;
      }
    }
  }

  /**
   * Why Edit's own work, which nobody here asked for, may not write it now (`Cloud.mayWrite` with `background`), or
   * null when it may: only while this machine holds its lock, taken or renewed since Edit started (a token kept from
   * before a restart may be another computer's by now), and someone works on it here (`worked`, or `working`: an agent
   * turn or a script import on it now), or a project made here that hasn't gone up yet. Never signed out, never one
   * nobody here has taken or only has open to look, and it never takes the lock itself.
   */
  backgroundRefusal(on: boolean, working = false): string | null {
    if (this.lock.kind === "provisional" && this.saved.rev === 0) return null;
    if (!on) return "signed out";
    if (this.lock.kind === "elsewhere") return `${displayName(this.lock.holder)} is editing it`;
    if (this.lock.kind !== "held") return "nobody here has it open";
    if (this.renewedAt === null) return "its lock isn't confirmed since Edit started";
    if (this.writePaused(now()) !== null) return "its cloud lock may have lapsed while renewals fail";

    // Open here only to look (Dec 2, #43): nobody has changed it here, so nothing of Edit's own changes it either.
    return this.worked || working ? null : "it's only open here: nobody has changed it on this computer";
  }

  /** Whether the held lock is due a renewal: every RENEW_EVERY, and a failed one again at its own `renewRetryAt`. */
  renewDue(now: number): boolean {
    if (this.renewRetryAt !== null && now < this.renewRetryAt) return false;
    return this.renewedAt === null || since(now, this.renewedAt) >= RENEW_EVERY;
  }

  /**
   * A renewal couldn't reach the cloud: tried again RENEW_RETRY on, whatever the pushes' backoff. The second in a row is
   * said (#96), with what failed and how long the lease has left: once it runs out another computer could take it.
   */
  renewFailed(now: number, why: string): string | null {
    this.offline = true;
    this.renewFailures += 1;
    this.renewRetryAt = now + RENEW_RETRY;
    // Said at the second in a row (one is a blip), once until a renewal goes.
    const unrenewed = this.unrenewedFor(now);
    if (unrenewed === null || this.renewFailures !== 2) return null;
    const left = Math.max(LEASE - unrenewed, 0);
    return `its lock hasn't been renewed for ${Math.round(unrenewed / 1000)} s (${why}): ${left > 0 ? `its lease runs out in ${Math.round(left / 1000)} s` : "its lease has run out"} unless a renewal gets through, and then another computer could take it`;
  }

  /** How long the held lock has gone unrenewed while its renewals fail (ms), or null while they go. */
  unrenewedFor(now: number): number | null {
    if (this.lock.kind !== "held" || this.renewFailures === 0 || this.renewedAt === null) return null;
    return since(now, this.renewedAt);
  }

  /**
   * Whether the held lock's lease needs renewing while another step runs (a
   * push or pull of a big project may take longer than the two-minute lease;
   * the step itself may not renew it).
   */
  keepAliveDue(now: number): boolean {
    if (this.lock.kind !== "held" || this.saved.token === undefined || this.renewing) return false;
    if (this.busy === null || this.busy === "Renew" || this.busy === "Release" || this.busy === "Acquire") return false;
    return this.renewedAt === null || since(now, this.renewedAt) >= RENEW_EVERY;
  }

  /**
   * Whether a write may go ahead (cloud on). Someone else's lock last seen a
   * while ago is asked about again: they may have let go.
   */
  permission(now: number): Permission {
    switch (this.lock.kind) {
      case "held": {
        const paused = this.writePaused(now);
        return paused === null ? { kind: "allow" } : { kind: "refuse", why: paused };
      }
      case "provisional":
        return { kind: "allow" };
      case "elsewhere":
        if (this.checkedAt === null || since(now, this.checkedAt) >= CHECK_EVERY) return { kind: "ask" };
        return { kind: "refuse", why: readOnly(this.lock.holder) };
      case "unknown":
        return { kind: "ask" };
    }
  }

  wrote(now: number): void {
    this.edits += 1;
    this.changedAt = now;
    this.closing = false;
    this.saved.dirty = true;
  }

  acquired(token: string, now: number): void {
    this.saved.token = token;
    this.lock = { kind: "held" };
    this.lapsed = false;
    this.renewedAt = now;
    if (this.asking) this.saved.worked = true;
    this.asking = false;
    this.succeeded();
  }

  /** Someone else holds it (this machine's changes are dealt with first). */
  elsewhere(holder: string, now: number): void {
    delete this.saved.token;
    delete this.saved.worked;
    this.asking = false;
    this.lock = { kind: "elsewhere", holder };
    this.lapsed = false;
    this.checkedAt = now;
    this.closing = false;
    this.succeeded();
  }

  /** The lock went (expired, or a commit was refused) but nobody else has it: take it again on the next step. */
  forgetLock(): void {
    delete this.saved.token;
    this.lock = { kind: "unknown" };
    this.lapsed = true;
  }

  released(): void {
    delete this.saved.token;
    delete this.saved.worked;
    this.asking = false;
    this.lock = { kind: "unknown" };
    this.lapsed = false;
    this.closing = false;
    this.renewedAt = null;
  }

  /** A push of the edits counted up to `edits` landed as cloud `rev`. */
  pushed(rev: number, edits: number): void {
    this.saved.rev = rev;
    if (this.edits === edits) this.saved.dirty = false;
    this.note = null;
    this.succeeded();
  }

  succeeded(): void {
    this.offline = false;
    this.failures = 0;
    this.retryAt = null;
    this.renewFailures = 0;
    this.renewRetryAt = null;
    // A refused sign-in is over once a call works again (Marc's Mac, Nov 18: "Sign in to Edit" kept under Needs
    // attention after a renewal, while he was signed in); other errors stay until what failed is done.
    if (this.note !== null && signInRefused(this.note.message)) this.note = null;
  }

  /** The cloud couldn't be reached: carry on locally and try again later. */
  unreachable(now: number): void {
    this.offline = true;
    this.backOff(now);
    if (this.lock.kind === "unknown") this.lock = { kind: "provisional" };
  }

  failed(message: string, now: number): void {
    this.note = { kind: "error", message };
    this.backOff(now);
  }

  backOff(now: number): void {
    this.failures += 1;
    const wait = Math.min(5_000 * 2 ** Math.min(Math.max(this.failures - 1, 0), 8), BACKOFF_MAX);
    this.retryAt = now + wait;
  }

  /** What the UI shows: `sync` is one of off, synced, pending, syncing, offline, readonly, error. */
  status(on: boolean): Record<string, unknown> {
    const holder = this.lock.kind === "elsewhere" ? this.lock.holder : null;
    const pushing = this.busy === "Push" || this.busy === "Pull";
    const sync = !on
      ? "off"
      : holder !== null
        ? "readonly"
        : pushing
            ? "syncing"
            : this.offline
              ? "offline"
              : this.note?.kind === "error"
                ? "error"
                : this.saved.dirty
                  ? "pending"
                  : "synced";
    return {
      cloud: true,
      dirty: this.saved.dirty,
      holder: holder === null ? null : displayName(holder),
      lock: this.lock.kind,
      // The one answer to "may this machine change it now" (the page's read-only, `permission`).
      writable: this.writable(),
      // A lock whose lease may have lapsed is a state of its own, shown beside any older cloud error.
      message: [this.writePaused(now()), this.note?.message ?? null].filter((one) => one !== null).join(" ") || null,
      unrenewed_s: (() => { const unrenewed = this.unrenewedFor(now()); return unrenewed === null ? undefined : Math.round(unrenewed / 1000); })(),
      missing: this.missing,
      on,
      rev: this.saved.rev,
      sync,
    };
  }
}

/** A Saved as serde reads it (defaults for what's missing), or null when it isn't one. */
function readSaved(value: unknown): Saved | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const fields = value as Record<string, unknown>;
  const rev = fields.rev ?? 0;
  const dirty = fields.dirty ?? false;
  const token = fields.token ?? null;
  if (typeof rev !== "number" || !Number.isInteger(rev) || rev < 0) return null;
  if (typeof dirty !== "boolean") return null;
  if (token !== null && typeof token !== "string") return null;
  const saved: Saved = { rev, dirty };
  if (token !== null) saved.token = token;
  // A lock a build from before #43 kept says nothing of it: that build let Edit's own work go on whatever it held, so
  // what was left under way then (a turn's renders) goes on after the update, as it would have (the #43 review).
  if (fields.worked === true || (token !== null && fields.worked === undefined)) saved.worked = true;
  const attempt = fields.attempt as Partial<Attempt> | undefined;
  if (typeof attempt?.base === "number" && typeof attempt.hash === "string") {
    const earlier = Array.isArray(attempt.earlier) ? attempt.earlier.filter((one): one is string => typeof one === "string") : [];
    saved.attempt = earlier.length === 0 ? { base: attempt.base, hash: attempt.hash } : { base: attempt.base, hash: attempt.hash, earlier };
  }
  return saved;
}

/** What's kept per project, as serde writes a `Saved` (token left out when None). */
function writeSaved(saved: Saved): Saved {
  const out: Saved = { rev: saved.rev, dirty: saved.dirty };
  if (saved.token !== undefined) out.token = saved.token;
  if (saved.attempt !== undefined) out.attempt = saved.attempt;
  if (saved.worked === true || saved.token !== undefined) out.worked = saved.worked === true;
  return out;
}

/** Cloud projects on this machine (one per server, attached to its store). */
export class Cloud implements CloudHook {
  readonly home: string;
  /** This machine's name, the default holder label. */
  readonly machine: string;
  private settings: Settings;
  readonly projects = new Map<string, Entry>();
  private store: Store | null = null;
  private permit = false;
  private waiter: (() => void) | null = null;
  stopped = false;
  /** Whether an agent turn or a script import runs on a project here (busy.ts `workingOn`, set by `attach`): Edit's own work on it may go meanwhile. */
  working: (id: string) => boolean = () => false;

  constructor(home: string, machine: string, settings: Settings = {}) {
    this.home = home;
    this.machine = machine;
    this.settings = settings;
  }

  /** Reads the setting and per-project state. */
  static open(home: string, machine: string): Cloud {
    const cloud = new Cloud(home, machine, readSettings(home));
    for (const [id, saved] of readState(home)) cloud.projects.set(id, new Entry(saved));
    return cloud;
  }

  /** Makes `store`'s writes go through this (the server's store). */
  attach(store: Store): void {
    this.store = store;
    store.attachCloud(this);
  }

  /** Whether cloud is on (a token: always on with one). */
  on(): boolean {
    return cloud.enabled();
  }

  /**
   * Who holds a lock from here: the name teammates see (the setting, else the
   * computer's) with this data folder's own id (sync_core.holderFor), or
   * `EDIT_CLOUD_HOLDER` as it is (tests). Stable across restarts, so this
   * folder takes its own lock back after one; never the computer's name
   * alone, which two Macs can share.
   */
  holder(): string {
    return holderFor(this.home, this.settings.holder ?? this.machine);
  }

  isCloud(id: string): boolean {
    return this.projects.has(id);
  }

  /** The project's cloud status for the UI (`{cloud: false}` for a project only on this machine). */
  status(id: string): Record<string, unknown> {
    const on = this.on();
    const entry = this.projects.get(id);
    return entry !== undefined ? entry.status(on) : { cloud: false, on };
  }

  /** Every cloud project's status, by id. */
  statuses(): Record<string, unknown> {
    const on = this.on();
    const out: Record<string, unknown> = {};
    for (const [id, entry] of this.projects) out[id] = entry.status(on);
    return out;
  }

  emit(id: string): void {
    this.store?.emit({ type: "cloud", id, status: this.status(id) });
  }

  persist(): void {
    const saved: Record<string, Saved> = {};
    for (const [id, entry] of this.projects) saved[id] = writeSaved(entry.saved);
    const dir = join(this.home, STATE_DIR);
    try {
      fs.mkdirSync(dir, { recursive: true });
      writePrivate(join(dir, STATE), JSON.stringify(saved, null, 2));
    } catch (error) {
      diag.warn("cloud", `saving cloud/${STATE}: ${diag.messageOf(error)}`);
    }
  }

  /** What `cloud_media.ensureLocal` found missing (null: nothing). */
  setMissing(id: string, missing: string | null): void {
    const changed = this.with(id, (entry) => {
      const changed = entry.missing !== missing;
      entry.missing = missing;
      return changed;
    });
    if (changed === true) this.emit(id);
  }

  with<T>(id: string, change: (entry: Entry) => T): T | undefined {
    const entry = this.projects.get(id);
    return entry === undefined ? undefined : change(entry);
  }

  /** Every project waiting out a failure is tried again now (remote support's unstick): how many were waiting. */
  retryNow(): number {
    let waiting = 0;
    for (const entry of this.projects.values()) {
      if (entry.retryAt === null) continue;
      entry.retryAt = null;
      waiting++;
    }
    this.wake();
    return waiting;
  }

  /** Wakes the loop (tokio's Notify::notify_one: a wake with nobody waiting is kept for the next wait). */
  wake(): void {
    const waiter = this.waiter;
    if (waiter !== null) {
      this.waiter = null;
      waiter();
    } else {
      this.permit = true;
    }
  }

  /** Waits `ms`, or until woken. */
  nap(ms: number): Promise<void> {
    if (this.permit) {
      this.permit = false;
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (this.waiter === done) this.waiter = null;
        resolve();
      }, ms);
      (timer as { unref?: () => void }).unref?.();
      const done = () => {
        clearTimeout(timer);
        resolve();
      };
      this.waiter = done;
    });
  }

  // -------------------------------------------------------------------------
  // The store's hooks (every write passes here).

  /**
   * Whether this machine may change project `id` now. Only a cloud project
   * someone else is editing is refused; one not asked about yet is asked
   * (once: an agent or a background job editing a project the editor hasn't
   * opened). Unreachable, it's allowed and queued.
   */
  async mayWrite(id: string, background: Background = false, confirm = false): Promise<void> {
    if (background !== false) {
      const refused = this.backgroundRefusal(id, background === "rescue");
      if (refused !== null) throw new NotHeldHere(id, refused);
      return;
    }
    if (!this.on()) return;
    const started = now();
    for (;;) {
      const entry = this.projects.get(id);
      if (entry === undefined) return;
      const permission = entry.permission(now());
      // `confirm` (work asked here, not an ordinary local edit): a provisional existing project isn't enough. Its lock
      // may be nobody's now that the cloud answers, so it is asked for at once; offline this still returns unconfirmed.
      const unconfirmed = confirm && entry.lock.kind === "provisional" && entry.saved.rev > 0;
      if (permission.kind === "allow" && !unconfirmed) return;
      if (permission.kind === "refuse") throw new Error(permission.why);
      if (entry.busy === null) {
        entry.busy = "Acquire";
        break;
      }
      if (now() - started > (QUICK + 5) * 1000) throw new Error("still checking who's editing this project; try again");
      await Bun.sleep(100);
    }
    try {
      await this.claim(id);
    } finally {
      this.with(id, (entry) => {
        entry.busy = null;
      });
      this.persist();
      this.emit(id);
      this.wake();
    }
  }

  /**
   * Why Edit's own work may not write project `id` now (`Entry.backgroundRefusal`), or null: always null for one only on
   * this machine. `rescue`: a file only this machine has going up (cloud_media.ts backfill), let through while the lock
   * is held here even when it's only open to look (Dec 9: a smoothed shot made on JJ's Mac Nov 21 never went up, the
   * project only opened there since, and every other computer's export had 11 s of black where it plays).
   */
  backgroundRefusal(id: string, rescue = false): string | null {
    const entry = this.projects.get(id);
    return entry === undefined ? null : entry.backgroundRefusal(this.on(), entry.lock.kind === "held" && (rescue || (!entry.worked && this.working(id))));
  }

  /** Whether this machine is the one editing project `id` now, for Edit's own work: its own project, or the cloud's with its lock held here. */
  holdsHere(id: string): boolean {
    return this.backgroundRefusal(id) === null;
  }

  /**
   * Takes the lock for a write (see `mayWrite`); a newer cloud version is
   * taken first, so the write lands on it (and is retried by its caller).
   */
  private async claim(id: string): Promise<void> {
    const holder = this.holder();
    const at = now();
    let acquired: Acquired;
    try {
      acquired = await remote.acquire(id, holder, false);
    } catch (error) {
      if (!(error instanceof ConvexFailure)) throw error;
      if (error.kind === "unreachable") {
        // Last seen in someone else's hands: still theirs.
        const theirs = this.with(id, (entry) => {
          entry.unreachable(at);
          entry.checkedAt = at;
          return entry.lock.kind === "elsewhere" ? entry.lock.holder : null;
        });
        if (theirs !== undefined && theirs !== null) throw new Error(readOnly(theirs));
        return;
      }
      throw new Error(`couldn't take the project's cloud lock: ${error.message}`);
    }
    if ("heldBy" in acquired) {
      const message = readOnly(acquired.heldBy);
      const dirty = this.dirty(id);
      this.with(id, (entry) => {
        entry.elsewhere(acquired.heldBy, at);
        // Changes made here are kept aside by the loop.
        entry.wantPull = dirty || entry.wantPull;
      });
      throw new Error(message);
    }
    const wasOurs =
      this.with(id, (entry) => {
        const ours = entry.lock.kind === "held" || entry.lapsed;
        entry.acquired(acquired.got, at);
        return ours;
      }) === true;
    hooks.held(id, wasOurs);
    let meta: Meta | null;
    try {
      meta = await remote.get(id);
    } catch {
      // A newer version over changes made here: the loop's next push meets
      // the conflict and keeps both.
      return;
    }
    if (meta !== null && meta.rev > this.savedRev(id) && !this.dirty(id)) {
      const project = withCreator(await remote.download(meta.bodyUrl), meta);
      // Asked again with nothing awaited before the take: a save that landed
      // here during the download (the lock was already ours) isn't written
      // over; the next push meets the newer version and keeps both.
      if (meta.rev > this.savedRev(id) && !this.dirty(id)) {
        this.take(id, project, meta.rev);
        this.with(id, (entry) => {
          entry.wantMedia = true;
        });
      }
    }
  }

  /**
   * A project was saved here. `work` (as the store says, from its caller: store.ts `update`'s `background` and
   * `upkeep`): a person's or an agent's change, not Edit's own upkeep, which makes it worked on here, so Edit's own work
   * on it may go from now.
   */
  wrote(id: string, work = true): void {
    const [flipped, worked] = this.with(id, (entry) => {
      const was = entry.saved.dirty;
      entry.wrote(now());
      return [!was, work && entry.workedOn()] as const;
    }) ?? [false, false];
    if (flipped || worked) this.persist();
    if (worked) this.nowWorked(id);
    this.wake();
  }

  /**
   * Someone here asked for work on `id` that Edit's own work does (an export or a look waiting on its graphics, effects.ts
   * `waitForRenders`): worked on here from now, kept until the lock goes. Asked before its lock is taken here (an export
   * right after the open, its lock still being asked for), it's kept in memory for when it is (`Entry.asking`): Edit's
   * own work still goes only once the lock is held (the #43 review), and nothing is written down for a lock nobody here
   * took. Not while another computer edits it.
   */
  asked(id: string): void {
    const worked =
      this.with(id, (entry) => {
        if (entry.lock.kind === "elsewhere") return false;
        if (entry.lock.kind !== "held") {
          entry.asking = true;
          return false;
        }
        return entry.workedOn();
      }) === true;
    if (!worked) return;
    this.persist();
    this.nowWorked(id);
  }

  /**
   * `asked`, and the lock taken for it when nobody holds it (Dec 4, nightly-112: `edit` making 5z2se's review link with
   * no window open waited out key-37's render, already drawn, then was told it "goes into the edit once it's open on
   * this computer", and only went through after `edit open`). An export asked here is someone working on it here, as a
   * change of theirs would be: the lock is taken as a write takes it (`mayWrite`: never from another computer, newer
   * cloud version brought down first), so the render is placed into the project and pushed like any of Edit's own work,
   * reaching a teammate's open copy through sync and found rendered when it's opened here later. Another computer's
   * lock, or no answer from the cloud, leaves it as `asked` does.
   */
  async askedHere(id: string): Promise<void> {
    this.asked(id);
    const entry = this.projects.get(id);
    if (!this.on() || entry === undefined || !entry.asking || (entry.lock.kind !== "unknown" && entry.lock.kind !== "provisional")) return;
    try {
      await this.mayWrite(id, false, true);
    } catch (error) {
      diag.info("cloud", `${id}: an export asked here couldn't take its lock: ${diag.messageOf(error)}`);
    }
  }

  /** What waited for someone to work on `id` here (an effect's render, its stand-in) may go now (`hooks.held`). */
  private nowWorked(id: string): void {
    try {
      hooks.held(id, true);
    } catch (error) {
      diag.warn("cloud", `${id}: starting what waited for it to be worked on here: ${diag.messageOf(error)}`);
    }
  }

  /** A push of `body` on cloud rev `base` is about to go: written down first (`ownSave`). */
  attempting(id: string, base: number, body: string): void {
    this.with(id, (entry) => {
      entry.saved.attempt = nextAttempt(entry.saved.attempt, base, bodyHash(body));
    });
    this.persist();
  }

  /** A project was made here: with cloud on it's a cloud project. */
  created(id: string): void {
    if (!this.on()) return;
    this.projects.set(id, Entry.fresh());
    this.persist();
    this.wake();
  }

  savedRev(id: string): number {
    return this.with(id, (entry) => entry.saved.rev) ?? 0;
  }

  dirty(id: string): boolean {
    return this.with(id, (entry) => entry.saved.dirty) ?? false;
  }

  /** Saves the cloud's `project` at `rev` as this machine's copy. */
  take(id: string, project: Project, rev: number): void {
    if (project.id !== id) throw new Error(`the cloud's body for ${id} holds project ${project.id}`);
    this.attached().putFromCloud(project, "cloud");
    let entry = this.projects.get(id);
    if (entry === undefined) {
      entry = new Entry({ rev: 0, dirty: false });
      this.projects.set(id, entry);
    }
    entry.saved.rev = rev;
    entry.saved.dirty = false;
    this.persist();
  }

  attached(): Store {
    if (this.store === null) throw new Error("cloud projects aren't attached to a store");
    return this.store;
  }

  // -------------------------------------------------------------------------
  // The UI's calls.

  /** The editor has `id` open (`client` says so every 30 s). */
  viewing(id: string, client: string): void {
    this.with(id, (entry) => {
      entry.viewers.set(client, now());
      entry.closing = false;
    });
    this.wake();
  }

  /** The editor closed `id`: push what's left and let the lock go. */
  closed(id: string, client: string): void {
    this.with(id, (entry) => {
      entry.viewers.delete(client);
      if (entry.viewers.size === 0) entry.closing = true;
    });
    this.wake();
  }

  /** Registers a project only on this machine as a cloud project, pushed as new. */
  adopt(id: string): void {
    if (!this.projects.has(id)) this.projects.set(id, Entry.fresh());
    this.persist();
    this.wake();
  }

  /** Forgets a project (deleted, or deleted from the cloud). */
  forget(id: string): void {
    this.projects.delete(id);
    this.persist();
  }
}

export function readSettings(home: string): Settings {
  try {
    const value = JSON.parse(fs.readFileSync(join(home, SETTINGS), "utf8")) as unknown;
    if (typeof value !== "object" || value === null || Array.isArray(value)) return {};
    const holder = (value as Record<string, unknown>).holder ?? null;
    if (holder !== null && typeof holder !== "string") return {};
    return holder === null ? {} : { holder };
  } catch {
    return {};
  }
}

/** What `cloud/projects.json` keeps (nothing when it won't read, as serde's `.ok()`). */
export function readState(home: string): Map<string, Saved> {
  const out = new Map<string, Saved>();
  // A file that won't read is set aside, never read as empty and written over (files.readState).
  const value = readStateFile(join(home, STATE_DIR, STATE), (message) => diag.warn("cloud", message));
  if (typeof value !== "object" || value === null || Array.isArray(value)) return out;
  for (const [id, given] of Object.entries(value as Record<string, unknown>)) {
    const saved = readSaved(given);
    // One entry that doesn't read is that project's, not every project's.
    if (saved === null) {
      diag.warn("cloud", `${id}'s cloud state in ${STATE} doesn't read: it's asked about again`);
      continue;
    }
    out.set(id, saved);
  }
  return out;
}

/** Writes `text` atomically, readable by this user only (it may hold lock tokens). */
export function writePrivate(path: string, text: string): void {
  const tmp = `${path}.${process.pid}.tmp`;
  try {
    const fd = fs.openSync(tmp, "w", 0o600);
    try {
      fs.fchmodSync(fd, 0o600);
      fs.writeSync(fd, text);
      fs.fsyncSync(fd);
    } finally {
      fs.closeSync(fd);
    }
    fs.renameSync(tmp, path);
  } catch (error) {
    fs.rmSync(tmp, { force: true });
    throw new Error(`saving ${path}: ${diag.messageOf(error)}`);
  }
}

/** What `commitProject` keeps beside a body, for listing without it (≤ 64 KB). */
export function summary(project: Project): Record<string, unknown> {
  return {
    clips: project.clips.length,
    cloudMedia: project.media.filter((media) => media.cloud !== undefined && media.cloud !== null).length,
    durationFrames: duration(project),
    fps: project.settings.fps,
    height: project.settings.height,
    media: project.media.length,
    style: project.style,
    subtitles: isSubtitled(project),
    // A subtitled video starting (kinds.ts): open to subtitlers too.
    footageOnly: shapeOf(project).footageOnly,
    width: project.settings.width,
    // A test project (dev_projects.ts): hidden on Home with the rest, on Macs that only have it in the cloud too.
    ...(project.origin === "dev" ? { dev: true, ...(project.shown === true ? { shown: true } : {}) } : {}),
    // Its channel (channels.ts): Home's filter, on Macs that only have it in the cloud too.
    ...(typeof project.channel === "string" && project.channel !== "" ? { channel: project.channel } : {}),
    // Its note, shown on Home on Macs that only have it in the cloud too.
    ...(typeof project.note === "string" && project.note !== "" ? { note: project.note } : {}),
  };
}

/** A cloud project's shape for `kinds`, from the summary its commits keep (none: an edit in the default style). */
export function cloudShape(given: unknown): kinds.Shape {
  const style = field(given, "style");
  return {
    style: STYLES.find((one) => one.value === style)?.value ?? "bodycam",
    subtitles: field(given, "subtitles") === true,
    footageOnly: field(given, "footageOnly") === true,
    channel: typeof field(given, "channel") === "string" ? (field(given, "channel") as string) : null,
  };
}

/** `value[name]`, null when it isn't there. */
function field(value: unknown, name: string): unknown {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const found = (value as Record<string, unknown>)[name];
  return found === undefined ? null : found;
}

function asU64(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null;
}

// ---------------------------------------------------------------------------
// Convex through the relay, and the bodies Convex stores.

type Acquired = { got: string } | { heldBy: string };
type Renewed = { yes: true } | { lost: string | null };

interface Meta {
  rev: number;
  bodyUrl: string;
  /** Who holds a live lease (expired ones are dropped). */
  holder: string | null;
  /** Who started it, as Convex keeps it (from the relay's verified token); null for projects from before. */
  createdBy: Creator | null;
  /** What its commits keep beside the body (`summary`): its kind of video. */
  summary: unknown;
  /** The holder whose save it is now (the computer it was last edited on), when Convex says. */
  updatedBy?: string | null;
}

/** Convex's `createdBy` as a project's `created_by`; null when it isn't one. */
export function creatorOf(value: unknown): Creator | null {
  const sub = field(value, "sub");
  const name = field(value, "name");
  if (typeof sub !== "string" || sub === "" || typeof name !== "string") return null;
  const picture = field(value, "picture");
  return typeof picture === "string" && picture !== "" ? { sub, name, picture } : { sub, name };
}

/** The cloud's body with who started it, from Convex, when the body itself doesn't say (started before Edit recorded it). */
function withCreator(project: Project, meta: Meta): Project {
  if ((project.created_by === undefined || project.created_by === null) && meta.createdBy !== null) project.created_by = meta.createdBy;
  return project;
}

export const remote = {
  async acquire(id: string, holder: string, force: boolean): Promise<Acquired> {
    if (guardsTeamProjects() && (await teamsProject(id, holder))) return { heldBy: GUARDED };
    const answer = await cloud.convexCall("mutation", "edit:acquireLock", { projectId: id, holder, force }, QUICK);
    if (field(answer, "acquired") === true) {
      const token = field(answer, "token");
      if (typeof token !== "string" || token === "") throw ConvexFailure.relay("acquireLock gave no token");
      return { got: token };
    }
    const heldBy = field(answer, "heldBy");
    return { heldBy: typeof heldBy === "string" ? heldBy : "Someone" };
  },

  async renew(id: string, token: string): Promise<Renewed> {
    const answer = await cloud.convexCall("mutation", "edit:renewLock", { projectId: id, lockToken: token }, RENEW_CALL);
    if (field(answer, "renewed") === true) return { yes: true };
    const until = asU64(field(answer, "until"));
    const live = until !== null && until > nowMs();
    const heldBy = field(answer, "heldBy");
    return { lost: live && typeof heldBy === "string" ? heldBy : null };
  },

  async release(id: string, token: string, quick = QUICK): Promise<void> {
    await cloud.convexCall("mutation", "edit:releaseLock", { projectId: id, lockToken: token }, quick);
  },

  async get(id: string): Promise<Meta | null> {
    const answer = await cloud.convexCall("query", "edit:getProject", { projectId: id }, QUICK);
    if (answer === null || answer === undefined) return null;
    const bodyUrl = field(answer, "bodyUrl");
    return {
      rev: asU64(field(answer, "rev")) ?? 0,
      bodyUrl: typeof bodyUrl === "string" ? bodyUrl : "",
      holder: liveHolder(field(answer, "lock")),
      createdBy: creatorOf(field(answer, "createdBy")),
      summary: field(answer, "summary"),
      updatedBy: typeof field(answer, "updatedBy") === "string" ? (field(answer, "updatedBy") as string) : null,
    };
  },

  async list(): Promise<unknown[]> {
    const answer = await cloud.convexCall("query", "edit:listProjects", {}, QUICK);
    return Array.isArray(answer) ? answer : [];
  },

  /** Whether there was a project to delete (its lock goes either way). */
  async delete(id: string, token: string | null): Promise<boolean> {
    const args: Record<string, unknown> = token !== null ? { projectId: id, lockToken: token } : { projectId: id };
    const answer = await cloud.convexCall("mutation", "edit:deleteProject", args, QUICK);
    return field(answer, "deleted") === true;
  },

  /** Uploads `project` and commits it as the rev after `base`: the new rev. */
  async push(project: Project, base: number, token: string | null, holder: string, quick = QUICK, slow = SLOW): Promise<number> {
    if (guardsTeamProjects() && (await teamsProject(project.id, holder))) throw ConvexFailure.function(readOnly(GUARDED), "locked", null);
    const body = JSON.stringify(project);
    const url = await cloud.convexCall("mutation", "edit:uploadUrl", {}, quick);
    if (typeof url !== "string") throw ConvexFailure.relay("uploadUrl gave no URL");
    const answer = await trace.step("send", () => http("POST", url, body, slow), { attrs: { bytes: byteLength(body) } });
    let storage: unknown = null;
    try {
      storage = field(JSON.parse(new TextDecoder().decode(answer)) as unknown, "storageId");
    } catch {
      storage = null;
    }
    if (typeof storage !== "string") throw ConvexFailure.relay("the upload gave no storage id");
    const args: Record<string, unknown> = {
      baseRev: base,
      bodySize: byteLength(body),
      holder,
      name: project.name,
      projectId: project.id,
      storageId: storage,
      summary: summary(project),
    };
    if (token !== null) args.lockToken = token;
    const committed = await cloud.convexCall("mutation", "edit:commitProject", args, quick);
    const rev = asU64(field(committed, "rev"));
    if (rev === null) throw ConvexFailure.relay("commitProject gave no rev");
    return rev;
  },

  /** The project stored at `url` (a `getProject` body URL). */
  async download(url: string): Promise<Project> {
    const bytes = await trace.step("fetch", async () => {
      const got = await http("GET", url, null, SLOW);
      trace.attrs({ bytes: got.length });
      return got;
    });
    let value: unknown;
    try {
      value = serdeParse(new TextDecoder().decode(bytes));
    } catch (error) {
      throw new Error(`the cloud's project file: ${diag.messageOf(error)}`);
    }
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      throw new Error("the cloud's project file: invalid type: expected struct Project");
    }
    return value as Project;
  },
};

/** Bodies read from the cloud by `cloudBody`, the newest read last: each read again only when its revision changed. */
const bodies = new Map<string, CloudBody>();
const BODIES_KEPT = 40;

export interface CloudBody {
  rev: number;
  project: Project;
  /** The keys under `edit/exports/` it names (its effects' renders among them). */
  exports: ReadonlySet<string>;
}

/**
 * Project `id` as the cloud has it now, read only: never opened, locked or saved here (channel_uses.ts reads a
 * channel's other edits with it, effect_cloud.ts what a body still plays). Fetched only when its revision changed;
 * null when the cloud hasn't it; thrown when it can't be read.
 */
export async function cloudBody(id: string): Promise<CloudBody | null> {
  const meta = await remote.get(id);
  if (meta === null || meta.bodyUrl === "") return null;
  let read = bodies.get(id);
  if (read?.rev !== meta.rev) {
    const project = await remote.download(meta.bodyUrl);
    const text = JSON.stringify(project);
    // As the relay's sweep reads a body (r2_sweep.ts `projectRefs`): a preview's address names its key URL-escaped.
    const unescaped = text.replace(/%([0-9A-Fa-f]{2})/gu, (_all, hex: string) => String.fromCharCode(parseInt(hex, 16)));
    const exports = new Set<string>();
    for (const [key] of `${text}\n${unescaped}`.matchAll(/edit\/exports\/[^"\\\n?&]+/gu)) exports.add(key);
    read = { rev: meta.rev, project, exports };
  }
  bodies.delete(id);
  bodies.set(id, read);
  while (bodies.size > BODIES_KEPT) bodies.delete(bodies.keys().next().value!);
  return read;
}

/**
 * The keys under `edit/exports/` project `id`'s body in the cloud names (its effects' renders among them), so a render
 * it still plays is never deleted for being old on this computer's list (effect_cloud.ts, #111): another computer may
 * have saved it since. Empty for a project the cloud hasn't; null when it couldn't be read now.
 */
export async function exportsNamedInCloud(id: string): Promise<ReadonlySet<string> | null> {
  if (!cloud.enabled()) return new Set();
  try {
    return (await cloudBody(id))?.exports ?? new Set();
  } catch (error) {
    diag.warn("cloud", `${id}: its body in the cloud wasn't read: ${diag.messageOf(error)}`);
    return null;
  }
}

/** The cloud's projects of channel `channel` (as their commits' summaries say), but test ones: null with the cloud off. */
export async function channelProjects(app: App, channel: string): Promise<{ id: string; name: string; updatedAt: number }[] | null> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null || !cloudProjects.on()) return null;
  return (await remote.list()).flatMap((item) => {
    const [id, name, summary] = [field(item, "projectId"), field(item, "name"), field(item, "summary")];
    if (typeof id !== "string" || typeof name !== "string" || field(summary, "channel") !== channel || field(summary, "dev") === true) return [];
    return [{ id, name, updatedAt: asU64(field(item, "updatedAt")) ?? 0 }];
  });
}

/** The holder of a lease that hasn't run out by this machine's clock. */
export function liveHolder(lock: unknown): string | null {
  const until = asU64(field(lock, "until"));
  if (until === null || until <= nowMs()) return null;
  const holder = field(lock, "holder");
  return typeof holder === "string" ? holder : null;
}

/**
 * One request to Convex's storage; the answer's body. A request that gets
 * nowhere is unreachable (offline), like the relay's.
 */
async function http(method: string, url: string, body: string | null, timeout: number): Promise<Uint8Array> {
  if (!url.startsWith("https://") && !url.startsWith("http://")) throw ConvexFailure.relay(`not a URL: ${takeChars(url, 60)}`);
  let response: Response;
  let answer: Uint8Array;
  try {
    response = await fetch(url, {
      method,
      body: body ?? undefined,
      headers: body !== null ? { "content-type": "application/json" } : {},
      signal: AbortSignal.timeout(timeout * 1000),
    });
    answer = await response.bytes();
  } catch (error) {
    throw ConvexFailure.unreachable(`could not reach the cloud: ${diag.scrub(diag.messageOf(error))}`);
  }
  if (response.status !== 200) {
    throw ConvexFailure.relay(`cloud storage answered ${response.status}: ${takeChars(new TextDecoder().decode(answer), 200)}`);
  }
  return answer;
}

// ---------------------------------------------------------------------------
// The loop.

let server: { cloud: Cloud; app: App } | null = null;

/** The cloud projects attached to `app`'s store, if any. */
export function cloudOf(app: App): Cloud | null {
  const hook = app.store.cloud();
  return hook instanceof Cloud ? hook : null;
}

/**
 * The server's cloud projects (`Cloud::open(home, machine)` then
 * `cloud_projects::start`): attaches the store's hook and starts the loop.
 */
export function start(app: App): Cloud {
  const cloudProjects = Cloud.open(app.store.home, app.machine);
  attach(app, cloudProjects);
  return cloudProjects;
}

/** Attaches `cloudProjects` to `app`'s store and runs its loop (tests attach their own). */
export function attach(app: App, cloudProjects: Cloud): void {
  cloudProjects.attach(app.store);
  cloudProjects.working = (id) => workingHere(app, id);
  // Signing out lets go of this machine's locks first, while its token still works.
  accounts.beforeSignOut(() => releaseAll(app));
  server ??= { cloud: cloudProjects, app };
  if (cloudProjects.on()) diag.info("cloud", `cloud on as ${cloudProjects.holder()} (${relay.url()})`);
  keepLooping(app, cloudProjects);
}

/**
 * The sync loop, supervised (round 3): one fiber that runs it and, if it
 * ever throws, says so and starts it again 5 s later, until it's stopped (it
 * stopped for the session without a word before the audit, Oct 23).
 */
function keepLooping(app: App, cloudProjects: Cloud): void {
  runtime.runFork(
    Effect.tryPromise(() => loop(app, cloudProjects)).pipe(
      Effect.tapError((error) => Effect.logError(`cloud sync stopped: ${diag.messageOf(error.cause)}; starting it again`)),
      Effect.retry(Schedule.spaced("5 seconds").pipe(Schedule.while(() => !cloudProjects.stopped))),
      Effect.ignore,
      inArea("cloud"),
    ),
  );
}

/** Stops `cloudProjects`' loop (tests; the server's runs until it exits). */
export function stop(cloudProjects: Cloud): void {
  cloudProjects.stopped = true;
  cloudProjects.wake();
  if (server?.cloud === cloudProjects) server = null;
}

/** Whether an agent turn or a script import is running on project `id` here (its lock is kept meanwhile): busy.ts's answer. */
function workingHere(app: App, id: string): boolean {
  try {
    return busy.workingOn(app, id);
  } catch {
    // Tests' stubbed services: nothing of theirs runs.
    return false;
  }
}

/** Whether Edit's own work on project `id` runs here (an effect's render): it keeps a held lock, never takes one. */
function keepingHere(app: App, id: string): boolean {
  try {
    return busy.keepsLock(app, id);
  } catch {
    return false;
  }
}

async function loop(app: App, cloudProjects: Cloud): Promise<void> {
  while (!cloudProjects.stopped) {
    if (cloudProjects.on()) {
      const at = now();
      const due: [string, Step][] = [];
      for (const [id, entry] of cloudProjects.projects) {
        if (entry.keepAliveDue(at)) {
          entry.renewing = true;
          void keepAlive(cloudProjects, id).finally(() => {
            entry.renewing = false;
          });
        }
        const step = entry.step(at, workingHere(app, id), keepingHere(app, id));
        if (step === null) continue;
        entry.busy = step;
        due.push([id, step]);
      }
      for (const [id, step] of due) {
        void (async () => {
          try {
            if (step === "Push" || step === "Pull") cloudProjects.emit(id);
            await runStep(app, cloudProjects, id, step);
          } finally {
            cloudProjects.with(id, (entry) => {
              entry.busy = null;
            });
            cloudProjects.persist();
            cloudProjects.emit(id);
            cloudProjects.wake();
          }
        })();
      }
    }
    await cloudProjects.nap(1000);
  }
}

/** Runs one step for `id` (the entry is marked busy meanwhile); a failure is noted on it. */
export async function runStep(app: App, cloudProjects: Cloud, id: string, step: Step): Promise<void> {
  try {
    switch (step) {
      case "Pull":
        await pull(app, cloudProjects, id);
        break;
      case "Media":
        cloudProjects.with(id, (entry) => {
          entry.wantMedia = false;
        });
        await cloudMedia.ensureLocal(app, id);
        break;
      case "Acquire":
        await acquire(app, cloudProjects, id, false);
        break;
      case "Push":
        await push(app, cloudProjects, id);
        break;
      case "Renew":
        await renew(app, cloudProjects, id);
        break;
      case "Release":
        await release(cloudProjects, id);
        break;
      case "Check":
        await check(app, cloudProjects, id);
        break;
    }
  } catch (error) {
    const message = isBug(error) ? crashed(`cloud ${step} ${id}`, error) : diag.messageOf(error);
    diag.warn("cloud", `${step} ${id}: ${message}`);
    cloudProjects.with(id, (entry) => entry.failed(message, now()));
  }
}

// ── What a failed call leads to (in Effect since Nov 1) ──
//
// Pure, so the promises are property-tested (test/cloud_merge.test.ts):
// offline never keeps or pulls; this machine's own lock is never "someone
// else's"; a conflict over changes here keeps them aside (projects/kept/) unless the
// cloud's rev is exactly this machine's own save whose answer was lost
// (8f67a6cf); losing the lock with changes here keeps them aside.

export type FailureDecision =
  | { readonly do: "offline" }
  | { readonly do: "lost"; readonly holder: string }
  | { readonly do: "retake-lock" }
  | { readonly do: "conflict" }
  | { readonly do: "error"; readonly message: string };

/** What a failed Convex call leads to, for this machine (`me`, its holder label). */
export function decideFailure(failure: { readonly kind: ConvexFailure["kind"]; readonly code: string | null; readonly heldBy: unknown; readonly message: string }, me: string): FailureDecision {
  if (failure.kind === "unreachable") return { do: "offline" };
  if (failure.code === "locked" && failure.kind === "function") {
    // Expired, or this holder's under another token: take it again.
    return typeof failure.heldBy === "string" && failure.heldBy !== me ? { do: "lost", holder: failure.heldBy } : { do: "retake-lock" };
  }
  if (failure.code === "conflict") return { do: "conflict" };
  return { do: "error", message: failure.message };
}

/**
 * Handles a failed call: offline is a retry, a refused lock is someone else's
 * turn, anything else an error (thrown).
 */
async function failure(app: App, cloudProjects: Cloud, id: string, given: unknown): Promise<void> {
  if (!(given instanceof ConvexFailure)) throw given;
  const decision = decideFailure({ kind: given.kind, code: given.code, heldBy: field(given.data, "heldBy"), message: given.message }, cloudProjects.holder());
  switch (decision.do) {
    case "offline":
      cloudProjects.with(id, (entry) => entry.unreachable(now()));
      return;
    case "lost":
      return lost(app, cloudProjects, id, decision.holder);
    case "retake-lock":
      cloudProjects.with(id, (entry) => entry.forgetLock());
      return;
    case "conflict":
      return conflict(app, cloudProjects, id);
    case "error":
      // The person reads it plainly (cloud.ts `readable`); the log keeps what Convex said, its request id with it, which
      // Convex's logs are searched by (Dec 4, #96: only "Edit's cloud had a problem" was left to go on).
      if (given.said.trim() !== decision.message) diag.warn("cloud", `${id}: Convex said: ${takeChars(diag.scrub(given.said), 300)}`);
      throw new Error(decision.message);
  }
}

/**
 * Takes the lock (`force`: from whoever has it), then catches up with the
 * cloud: a newer version is pulled (or, over changes made here, kept beside
 * them as a conflict).
 */
async function acquire(app: App, cloudProjects: Cloud, id: string, force: boolean): Promise<void> {
  const holder = cloudProjects.holder();
  let acquired: Acquired;
  try {
    acquired = await remote.acquire(id, holder, force);
  } catch (error) {
    return failure(app, cloudProjects, id, error);
  }
  if ("got" in acquired) {
    const wasOurs =
      cloudProjects.with(id, (entry) => {
        const ours = entry.lock.kind === "held" || entry.lapsed;
        entry.acquired(acquired.got, now());
        return ours;
      }) === true;
    hooks.held(id, wasOurs);
    return catchUp(app, cloudProjects, id);
  }
  if (acquired.heldBy === holder) return;
  return lost(app, cloudProjects, id, acquired.heldBy);
}

/**
 * With the lock just taken: a newer cloud version comes here (a conflict when
 * there are changes here too); a project deleted from the cloud stays on this
 * machine only.
 */
async function catchUp(app: App, cloudProjects: Cloud, id: string): Promise<void> {
  let meta: Meta | null;
  try {
    meta = await remote.get(id);
  } catch (error) {
    return failure(app, cloudProjects, id, error);
  }
  const rev = cloudProjects.savedRev(id);
  const dirty = cloudProjects.dirty(id);
  if (meta !== null) {
    if (meta.rev > rev && dirty) return conflict(app, cloudProjects, id);
    if (meta.rev > rev) return pull(app, cloudProjects, id);
    return;
  }
  // Deleted from the cloud by a teammate (it had been pushed): this
  // machine's copy stays, as a project here only.
  if (rev > 0) {
    await release(cloudProjects, id);
    cloudProjects.forget(id);
    diag.info("cloud", `${id} was deleted from the cloud; kept on this machine only`);
  }
}

/** Takes the cloud's version (and the footage it needs here). */
async function pull(app: App, cloudProjects: Cloud, id: string): Promise<void> {
  // Its time in the timings (`edit timings --category sync`), never a line of its own: failures say themselves (`failure`).
  const job = trace.job("sync", "pull", { subject: id, silent: true });
  try {
    await trace.within(job, () => pullTimed(app, cloudProjects, id, job));
    job.end();
  } catch (error) {
    job.fail(error);
    throw error;
  }
}

async function pullTimed(app: App, cloudProjects: Cloud, id: string, job: trace.Span): Promise<void> {
  cloudProjects.with(id, (entry) => {
    entry.wantPull = false;
  });
  let fetched: [Project, number] | null;
  let meta: Meta | null = null;
  try {
    meta = await remote.get(id);
    if (meta === null) {
      fetched = null;
    } else {
      let project: Project;
      try {
        project = withCreator(await remote.download(meta.bodyUrl), meta);
      } catch (error) {
        if (error instanceof ConvexFailure || isBug(error)) throw error;
        throw ConvexFailure.relay(diag.messageOf(error));
      }
      fetched = [project, meta.rev];
    }
  } catch (error) {
    job.end("failed", diag.messageOf(error));
    return failure(app, cloudProjects, id, error);
  }
  if (fetched === null) throw new Error("it isn't in the cloud any more");
  const [project, rev] = fetched;
  job.set({ rev });
  // Changes made here since are kept, never overwritten.
  if (cloudProjects.dirty(id)) keepOurs(app, cloudProjects, id, null);
  cloudProjects.take(id, project, rev);
  // Its footage is a step of its own, so renewing the lock never waits on a
  // long download.
  cloudProjects.with(id, (entry) => {
    entry.wantMedia = true;
  });
}

/**
 * Keeps this machine's version of `id` aside for good before the cloud's is
 * taken (`Store.keepAside`, `projects/kept/<id>/`; Sphe, Nov 15: "eradicate
 * conflicted copies"): what didn't reach the cloud is never lost, never
 * rotated out with the history, and no "(conflicted copy)" project appears
 * on everyone's Home. The agent lists it (edit_history) and brings it back
 * (undo_changes' `kept`). The person here is told once, in a line.
 */
function keepOurs(app: App, cloudProjects: Cloud, id: string, tookOver: string | null): void {
  const live = app.store.get(id);
  if (live === null) return;
  let kept: string;
  try {
    kept = app.store.keepAside(id, live.project);
  } catch (error) {
    // Not kept: the cloud's isn't taken over it either (the sync tries again).
    throw new Error(`keeping ${id}'s changes aside: ${diag.messageOf(error)}`);
  }
  diag.warn("cloud", `${id}: ${tookOver === null ? "a conflict" : `${displayName(tookOver)} took over`}; this machine's changes kept aside (projects/kept/${id}/${kept}.json)`);
  const name = live.project.name;
  const back = ": ask the agent to bring them back";
  const message =
    tookOver !== null
      ? `${displayName(tookOver)} took over “${name}” before your last changes reached the cloud. They're kept on this computer${back}.`
      : `“${name}” was changed on another computer meanwhile, so that version is open. Your last changes are kept on this computer${back}.`;
  cloudProjects.with(id, (entry) => {
    entry.saved.dirty = false;
    delete entry.saved.attempt;
    entry.note = null;
  });
  app.store.emit({ type: "cloud-conflict", id, message });
}

/** The cloud has moved on past this machine's base: keep ours aside, take theirs. */
async function conflict(app: App, cloudProjects: Cloud, id: string): Promise<void> {
  if (await ownSave(app, cloudProjects, id)) return;
  if (cloudProjects.dirty(id)) keepOurs(app, cloudProjects, id, null);
  return pull(app, cloudProjects, id);
}

/**
 * Whether the "conflict" is this machine's own save: one whose answer was
 * lost (a timeout under load, Edit quitting) but which landed, so the cloud's
 * next rev is exactly what was sent. Then it's taken as saved, and nothing is
 * copied (card 2 of Oct 28: a lost answer, then "saved elsewhere since rev
 * 23", and a "(conflicted copy)" of a project nobody else was editing). The
 * attempt is written down before the push goes (`Saved.attempt`), so this
 * holds across a restart too: the quit's push whose answer never came.
 */
async function ownSave(app: App, cloudProjects: Cloud, id: string): Promise<boolean> {
  const attempt = cloudProjects.with(id, (entry) => entry.saved.attempt);
  if (attempt === undefined) return false;
  try {
    const meta = await remote.get(id);
    if (meta === null || meta.rev !== attempt.base + 1 || meta.bodyUrl === "") return false;
    const body = new TextDecoder().decode(await http("GET", meta.bodyUrl, null, SLOW));
    const landed = bodyHash(body);
    if (!isOwnSave(attempt, { rev: meta.rev, bodyHash: landed })) return false;
    const live = app.store.get(id);
    // Unchanged since the push that landed: saved; changed since (or a later push of it never landed): pushed again on top of it.
    const still = live !== null && bodyHash(JSON.stringify(hooks.outgoing(app, id, live.project))) === landed;
    cloudProjects.with(id, (entry) => {
      entry.saved.rev = meta.rev;
      entry.saved.dirty = !still;
      delete entry.saved.attempt;
      entry.note = null;
      entry.succeeded();
    });
    cloudProjects.persist();
    diag.info("cloud", `${id}: the cloud's rev ${meta.rev} is this machine's own save (its answer was lost): taken as saved, no copy`);
    return true;
  } catch (error) {
    diag.warn("cloud", `${id}: checking whether a conflict is its own lost save: ${diag.messageOf(error)}`);
    return false;
  }
}

/** Told when someone else takes over a project this machine held (the agent stops its turn there: agent.ts). */
export const hooks: { tookOver: (app: App, id: string, holder: string) => void; held: (id: string, wasOurs: boolean) => void; outgoing: (app: App, id: string, project: Project) => Project } = {
  tookOver: (app, id, holder) => (app.agents as { lockLost?: (project: string, holder: string) => void } | undefined)?.lockLost?.(id, displayName(holder)),
  /** This machine took the project's lock: what only the computer editing it does may go now (effects.ts renders). */
  held: () => {},
  /** The project as the cloud is sent it (effects.ts `forCloud`: a render's clear still is this computer's alone). */
  outgoing: (_app, _id, project) => project,
};

/** Someone else took over a project held here: the editor and the agent panel hear it at once, and a turn running on it stops. */
function tookOver(app: App, id: string, holder: string): void {
  const name = displayName(holder);
  diag.info("cloud", `${id}: ${name} took over`);
  app.store.emit({ type: "cloud-lost", id, holder: name, message: `${name} took over this project, so it's read-only here now.` });
  try {
    hooks.tookOver(app, id, holder);
  } catch (error) {
    diag.warn("cloud", `${id}: stopping the work on it after ${name} took over: ${diag.messageOf(error)}`);
  }
}

/** Someone else has the lock: changes made here are kept aside, the editor goes read-only and shows their version. */
async function lost(app: App, cloudProjects: Cloud, id: string, holder: string): Promise<void> {
  const hadChanges = cloudProjects.dirty(id);
  const held = cloudProjects.with(id, (entry) => entry.lock.kind === "held") === true;
  if (hadChanges) keepOurs(app, cloudProjects, id, holder);
  cloudProjects.with(id, (entry) => entry.elsewhere(holder, now()));
  // Taken over while this machine had it: the editor and the agent panel hear it now, and a turn running here stops (it could save nothing more).
  if (held) tookOver(app, id, holder);
  let newer: boolean;
  try {
    const meta = await remote.get(id);
    newer = meta !== null && meta.rev > cloudProjects.savedRev(id);
  } catch (error) {
    return failure(app, cloudProjects, id, error);
  }
  if (afterLost(hadChanges, newer).pull) await pull(app, cloudProjects, id);
}

/** A push this long is said in the log as it ends (the rest are in the timings). */
const PUSH_SAID_MS = 30_000;

async function push(app: App, cloudProjects: Cloud, id: string): Promise<void> {
  const live = app.store.get(id);
  if (live === null) {
    cloudProjects.forget(id);
    return;
  }
  const state = cloudProjects.with(id, (entry) => [entry.saved.rev, entry.saved.token ?? null, entry.edits] as const);
  if (state === undefined) return;
  const [base, token, edits] = state;
  const started = performance.now();
  let rev: number;
  const sent = hooks.outgoing(app, id, live.project);
  // What's being sent, written down before it goes: an answer lost (a timeout, Edit quitting) is known as ours later (`ownSave`).
  cloudProjects.attempting(id, base, JSON.stringify(sent));
  // Its time in the timings (`edit timings --category sync`: the send, the Convex calls), not a line each push (a
  // thousand "cloud: push took 4.1 s" in a week's log); one that takes `PUSH_SAID_MS` is said.
  const job = trace.job("sync", "push", { subject: id, silent: true, attrs: { base } });
  try {
    rev = await trace.within(job, () => remote.push(sent, base, token, cloudProjects.holder()));
  } catch (error) {
    job.fail(error);
    return failure(app, cloudProjects, id, error);
  }
  job.set({ rev });
  job.end();
  const took = performance.now() - started;
  diag.keep("cloud: push", took);
  if (took >= PUSH_SAID_MS) diag.info("cloud", `${id}: push of rev ${rev} took ${diag.human(took)} (${job.id})`);
  cloudProjects.with(id, (entry) => {
    entry.pushed(rev, edits);
    delete entry.saved.attempt;
  });
  // Whatever the edit uses that isn't in the cloud yet goes up.
  cloudMedia.backfillSoon(app, id);
}

async function renew(app: App, cloudProjects: Cloud, id: string): Promise<void> {
  const token = cloudProjects.with(id, (entry) => entry.saved.token ?? null) ?? null;
  if (token === null) {
    cloudProjects.with(id, (entry) => entry.forgetLock());
    return;
  }
  let renewed: Renewed;
  try {
    renewed = await remote.renew(id, token);
  } catch (error) {
    // Couldn't reach the cloud: tried again on its own short wait, never the pushes' backoff (#96).
    if (error instanceof ConvexFailure && (error.kind === "unreachable" || (error.kind === "relay" && (error.status === 408 || error.status === 429 || (error.status ?? 0) >= 500)))) {
      const risk = cloudProjects.with(id, (entry) => entry.renewFailed(now(), error.message)) ?? null;
      if (risk !== null) diag.warn("cloud", `${id}: ${risk}`);
      return;
    }
    return failure(app, cloudProjects, id, error);
  }
  if ("yes" in renewed) {
    const first = cloudProjects.with(id, (entry) => {
      const first = entry.renewedAt === null;
      entry.renewedAt = now();
      entry.succeeded();
      return first;
    });
    // A lock kept from before a restart, confirmed this machine's: what waited for that (Edit's own work) may go now.
    if (first === true) hooks.held(id, true);
    return;
  }
  if (renewed.lost !== null && renewed.lost !== cloudProjects.holder()) return lost(app, cloudProjects, id, renewed.lost);
  cloudProjects.with(id, (entry) => entry.forgetLock());
}

/**
 * Renews the lease beside a long step. Only a renewal: a lock found lost is
 * left to the step running (its push or pull meets it and deals with it).
 */
export async function keepAlive(cloudProjects: Cloud, id: string): Promise<void> {
  const token = cloudProjects.with(id, (entry) => entry.saved.token ?? null) ?? null;
  if (token === null) return;
  try {
    const renewed = await remote.renew(id, token);
    if ("yes" in renewed) {
      cloudProjects.with(id, (entry) => {
        if (entry.saved.token === token) entry.renewedAt = now();
      });
    }
  } catch (error) {
    diag.warn("cloud", `renewing ${id} during a long transfer: ${diag.messageOf(error)}`);
  }
}

async function release(cloudProjects: Cloud, id: string): Promise<void> {
  const token = cloudProjects.with(id, (entry) => entry.saved.token ?? null) ?? null;
  cloudProjects.with(id, (entry) => entry.released());
  if (token === null) return;
  try {
    await remote.release(id, token);
  } catch {
    // Offline, the lease runs out by itself in two minutes.
  }
}

/** A cloud project this machine holds the lock of, and what keeps it here (`edit hold`). */
export interface HeldHere {
  id: string;
  name: string | null;
  rev: number;
  /** Renewed or taken since Edit started (one kept from before a restart isn't, until its renewal). */
  confirmed: boolean;
  /** What keeps the lock here: the editor open, an agent turn or import, Edit's own work, changes not pushed yet. */
  keeping: string[];
  /** While its renewals fail: how long it has gone unrenewed (s), of its two-minute lease (#96). */
  unrenewed_s?: number;
}

/**
 * The cloud projects this machine holds, each with what keeps it (`GET /api/cloud/held`, `edit hold`): before Dec 1
 * nothing said which projects kenobi held, and it held SMART Cops while mandalorian exported it (#35).
 */
export function heldHere(app: App): HeldHere[] {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null) return [];
  const at = now();
  const out: HeldHere[] = [];
  for (const [id, entry] of cloudProjects.projects) {
    if (entry.lock.kind !== "held") continue;
    const keeping: string[] = [];
    if (entry.watched(at)) keeping.push("open in the editor here");
    if (workingHere(app, id)) keeping.push("an agent turn or an import here");
    if (keepingHere(app, id)) keeping.push("Edit's own work here (an effect's render)");
    if (entry.saved.dirty) keeping.push("changes not pushed yet");
    else if (entry.lingering(at)) keeping.push("a change just made here");
    const unrenewed = entry.unrenewedFor(at);
    out.push({ id, name: app.store.get(id)?.project.name ?? null, rev: entry.saved.rev, confirmed: entry.renewedAt !== null, keeping, ...(unrenewed === null ? {} : { unrenewed_s: Math.round(unrenewed / 1000) }) });
  }
  return out;
}

/**
 * Lets go of project `id`'s lock here (`POST /api/projects/{id}/cloud/release`, `edit release`): its changes pushed
 * first (a lock let go with changes waiting would be taken again to push them), the editors here told it's closed, and
 * Edit's own work on it left to wait (it never takes a lock). Refused while an agent turn or an import runs on it here.
 */
export async function releaseHere(app: App, id: string): Promise<Record<string, unknown>> {
  const cloudProjects = cloudOf(app);
  const entry = cloudProjects?.projects.get(id);
  if (cloudProjects === null || entry === undefined) throw new Error("this isn't a cloud project");
  if (entry.lock.kind !== "held" && entry.lock.kind !== "provisional") return { released: false, held: false, lock: entry.lock.kind };
  if (workingHere(app, id)) throw new Error("an agent turn or an import runs on it here: stop it first (edit agents, edit jobs)");
  for (const began = now(); entry.busy !== null; ) {
    if (now() - began > (QUICK + 5) * 1000) throw new Error("its cloud sync is busy; try again in a moment");
    await Bun.sleep(100);
  }
  const watched = entry.watched(now());
  // Closed for the push (no wait for the edits to settle) and the release; put back as they were unless it was let go:
  // left cleared, a push that failed here went up later by itself and let the lock go after all, from a project still
  // open in the editor here (the Dec 1 review of #35).
  const viewers = new Map(entry.viewers);
  const closing = entry.closing;
  let letGo = false;
  entry.viewers.clear();
  entry.closing = true;
  try {
    if (entry.saved.dirty) {
      entry.busy = "Push";
      await runStep(app, cloudProjects, id, "Push");
      if (entry.saved.dirty || entry.lock.kind !== "held") throw new Error(`its changes didn't go up, so it's kept here: ${entry.note?.message ?? "try again"}`);
    }
    entry.busy = "Release";
    await release(cloudProjects, id);
    letGo = true;
  } finally {
    if (!letGo) {
      // One that said it's open meanwhile, or a write since (each sets closing false), stays as it now is.
      for (const [client, seen] of viewers) if (!entry.viewers.has(client)) entry.viewers.set(client, seen);
      if (entry.closing) entry.closing = closing;
    }
    entry.busy = null;
    cloudProjects.persist();
    cloudProjects.emit(id);
    cloudProjects.wake();
  }
  diag.info("cloud", `${id}: its lock let go from the edit command`);
  return { released: true, held: false, ...(watched ? { note: "it was open in the editor here, which takes it back on its next look unless it's closed" } : {}) };
}

/** Someone else holds it and it's open here: when they let go, take it (with their latest version). */
async function check(app: App, cloudProjects: Cloud, id: string): Promise<void> {
  cloudProjects.with(id, (entry) => {
    entry.checkedAt = now();
  });
  let meta: Meta | null;
  try {
    meta = await remote.get(id);
  } catch (error) {
    return failure(app, cloudProjects, id, error);
  }
  if (meta === null) return;
  const holder = meta.holder;
  const newer = meta.rev > cloudProjects.savedRev(id);
  if (holder !== null && holder !== cloudProjects.holder()) {
    cloudProjects.with(id, (entry) => {
      entry.lock = { kind: "elsewhere", holder };
    });
    if (newer) await pull(app, cloudProjects, id);
    return;
  }
  // Free (they let go): editable here again, their last changes brought in;
  // the lock is taken next (`Entry.step`) while it's open here.
  const wants = cloudProjects.with(id, (entry) => entry.saved.dirty) === true;
  if (wants) return acquire(app, cloudProjects, id, false);
  cloudProjects.with(id, (entry) => {
    if (entry.lock.kind === "elsewhere") entry.forgetLock();
  });
  cloudProjects.emit(id);
  if (newer) await pull(app, cloudProjects, id);
}

// ---------------------------------------------------------------------------
// Requests from the UI.

/** How long after an open the page player's block prefetch starts: time for Edit.app's window to claim the project. */
const PAGE_PREFETCH_DELAY_MS = 3_000;

/**
 * Opens `id` in the editor for `client`: a project only in the cloud is
 * downloaded first; the lock is asked for (or who has it found out) before
 * answering, so the editor knows whether it's read-only. Offline answers at
 * once and edits are queued.
 */
export async function open(app: App, id: string, client: string): Promise<Record<string, unknown>> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null) return { cloud: false, on: false };
  if (!cloudProjects.on()) return cloudProjects.status(id);
  if (app.store.get(id) === null) await download(app, cloudProjects, id);
  const why = app.store.unavailable(id);
  if (why !== null) throw new ApiError(403, why);
  cloudProjects.viewing(id, client);
  // The page player's proxies read ahead in blocks from the start, behind the viewer's own reads (step 5); the
  // page's playhead moves it on. A moment later than the open: a page in Edit.app's window asks where the window
  // reads from first (native_preview.ts), and the window's project takes whole copies instead, never blocks.
  setTimeout(() => {
    if (app.store.get(id) === null) return;
    void cloudMedia.prefetchProject(app, id).catch((error: unknown) => diag.warn("cloud", `reading ${id}'s proxies ahead: ${diag.messageOf(error)}`));
  }, PAGE_PREFETCH_DELAY_MS).unref?.();
  const step = cloudProjects.with(id, (entry) => {
    // A new look: what was said last time has been seen.
    entry.note = null;
    if (entry.busy !== null) return null;
    const next: Step | null = entry.lock.kind === "unknown" || entry.lock.kind === "provisional" ? "Acquire" : entry.lock.kind === "elsewhere" ? "Check" : null;
    // A step about to run anyway goes now.
    entry.retryAt = null;
    entry.busy = next;
    return next;
  });
  if (step !== undefined && step !== null) {
    try {
      await runStep(app, cloudProjects, id, step);
    } finally {
      cloudProjects.with(id, (entry) => {
        entry.busy = null;
      });
      cloudProjects.persist();
      cloudProjects.emit(id);
    }
  }
  // Footage this machine no longer has (its cache cleared, a project last
  // edited elsewhere) comes back too, not only after a pull: Mom Leaves 5
  // Kids' proxies were gone from the cache and opening it fetched nothing.
  const live = app.store.get(id);
  if (live !== null && live.project.media.some((media) => media.cloud != null && !isFile(media.path))) {
    cloudProjects.with(id, (entry) => {
      entry.wantMedia = true;
    });
  }
  cloudMedia.backfillSoon(app, id);
  return cloudProjects.status(id);
}

/** A project only the cloud has, brought here as opening it does, without opening it (dev_projects.ts marks it then). */
export async function fetchHere(app: App, id: string): Promise<void> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null || !cloudProjects.on() || app.store.get(id) !== null) return;
  await download(app, cloudProjects, id);
}

async function download(app: App, cloudProjects: Cloud, id: string): Promise<void> {
  if (!validId(id)) throw new Error("no such project");
  if (!cloudProjects.projects.has(id)) cloudProjects.projects.set(id, new Entry({ rev: 0, dirty: false }));
  let fetched: [Project, number] | null;
  let meta: Meta | null = null;
  try {
    meta = await remote.get(id);
    // Not brought here for someone who can't work on its kind of video.
    if (meta !== null && !kinds.mayWork(cloudShape(meta.summary))) {
      cloudProjects.forget(id);
      throw new ApiError(403, kinds.unavailable(cloudShape(meta.summary)));
    }
    fetched = meta === null ? null : [withCreator(await remote.download(meta.bodyUrl), meta), meta.rev];
  } catch (error) {
    if (isBug(error) || error instanceof ApiError) throw error;
    cloudProjects.forget(id);
    throw new Error(`Couldn't download it from the cloud: ${diag.messageOf(error)}`);
  }
  if (fetched === null) {
    cloudProjects.forget(id);
    throw new Error("no such project");
  }
  const [project, rev] = fetched;
  madeOnKnown.set(id, madeOnName(meta?.updatedBy ?? null));
  cloudProjects.take(id, project, rev);
  diag.info("cloud", `${id} downloaded from the cloud (rev ${rev})`);
  // The editor opens now; the footage follows in the background, and the research another Mac did.
  void cloudMedia.ensureLocal(app, id).catch((error: unknown) => {
    diag.warn("cloud", `fetching ${id}'s footage: ${diag.messageOf(error)}`);
  });
  void researchCloud.pull(app, id).catch((error: unknown) => {
    diag.warn("cloud", `fetching ${id}'s research: ${diag.messageOf(error)}`);
  });
  // Its chat too, so the conversation continues here (chat_sync.ts).
  void chatSync.pull(app.store, id, (app.agents as { chatLoaded?: (project: string) => boolean }).chatLoaded?.(id) ?? false).catch((error: unknown) => {
    diag.warn("cloud", `fetching ${id}'s chat: ${diag.messageOf(error)}`);
  });
  // And its agent's teaching draft (teaching_draft.ts), so what could be taught from it is still there.
  void teachingDraft.pull(app.store, id).catch((error: unknown) => {
    diag.warn("cloud", `fetching ${id}'s teaching draft: ${diag.messageOf(error)}`);
  });
}

/** Whose Mac each project was last edited on, by id, as people see it (null: not said). */
const madeOnKnown = new Map<string, string | null>();

/** "Lauana's MacBook Pro#3f2a" → "Lauana's Mac"; a computer named otherwise as it is. */
export function madeOnName(holder: string | null): string | null {
  if (holder === null) return null;
  const name = displayName(holder).trim();
  if (name === "") return null;
  const owner = /^(.+?)['’]s\b/.exec(name);
  return owner === null ? name : `${owner[1]}'s Mac`;
}

/**
 * The computer project `id` was last edited on (footage_ready.ts: "This edit was made on Lauana's Mac"): said by
 * the cloud when it was downloaded, else asked once in the background (null until it answers); null when it's
 * this one or nobody says.
 */
export function madeOn(app: App, id: string): string | null {
  const cloudProjects = cloudOf(app);
  const mine = cloudProjects === null ? null : madeOnName(cloudProjects.holder());
  const known = madeOnKnown.get(id);
  if (known !== undefined) return known === mine ? null : known;
  if (cloudProjects === null || !cloudProjects.on()) return null;
  madeOnKnown.set(id, null);
  void remote
    .get(id)
    .then((meta) => madeOnKnown.set(id, madeOnName(meta?.updatedBy ?? null)))
    .catch(() => madeOnKnown.delete(id));
  return null;
}

/**
 * `edit take <id>` (#89), the counterpart of `edit release`: a cloud project brought to this machine as opening it
 * does (its footage is asked for beside it, footage_map.ts `pull`), and who's editing it now. Its lock isn't taken:
 * held, it would go again at once with nobody working on it here (`Entry.step`); the first change made here takes it,
 * and one held by another machine is said, with Take over in the editor to take it from them.
 */
export async function takeHere(app: App, id: string): Promise<{ brought: boolean; cloud: boolean; holder: string | null }> {
  const cloudProjects = cloudOf(app);
  const here = app.store.get(id) !== null;
  if (cloudProjects === null || !cloudProjects.on()) {
    if (here) return { brought: false, cloud: false, holder: null };
    throw new Error("this Edit isn't signed in, so a cloud project can't be brought here (edit login)");
  }
  if (here && !cloudProjects.isCloud(id)) return { brought: false, cloud: false, holder: null };
  await fetchHere(app, id);
  const meta = await remote.get(id);
  const holder = meta?.holder ?? null;
  return { brought: !here, cloud: true, holder: holder === null || holder === cloudProjects.holder() ? null : displayName(holder) };
}

/** Takes the lock from whoever has it and shows their latest version. */
export async function takeOver(app: App, id: string): Promise<Record<string, unknown>> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null) throw new Error("cloud is off");
  if (!cloudProjects.on() || !cloudProjects.isCloud(id)) throw new Error("this isn't a cloud project");
  let waited = 0;
  while ((cloudProjects.with(id, (entry) => entry.busy !== null) ?? false) && waited < 300) {
    await Bun.sleep(100);
    waited += 1;
  }
  cloudProjects.with(id, (entry) => {
    entry.busy = "Acquire";
  });
  try {
    await acquire(app, cloudProjects, id, true);
  } finally {
    cloudProjects.with(id, (entry) => {
      entry.busy = null;
    });
    cloudProjects.persist();
    cloudProjects.emit(id);
  }
  return cloudProjects.status(id);
}

/**
 * Moves a project only on this machine to the cloud; its media follow in the
 * background after the first push (`cloud_media.backfillSoon`).
 */
export async function moveToCloud(app: App, id: string, footage = true): Promise<Record<string, unknown>> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null) throw new Error("cloud is off");
  if (!cloudProjects.on()) throw new Error("Cloud is off: this build has no cloud token.");
  if (app.store.get(id) === null) throw new Error("no such project");
  // Only the project (to list and archive it from Repack), not its footage.
  if (!footage) cloudMedia.setNoFootage(app.store.home, id, true);
  cloudProjects.adopt(id);
  cloudProjects.emit(id);
  return cloudProjects.status(id);
}

/**
 * Deletes `id` from the cloud (before it's deleted here): refused while
 * someone else is editing it, or while the cloud can't be reached. Whether
 * the cloud had it.
 */
export async function remove(app: App, id: string): Promise<boolean> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null) return false;
  const local = app.store.get(id) !== null;
  if (!cloudProjects.on() || !validId(id)) {
    cloudProjects.forget(id);
    return false;
  }
  if (local && !cloudProjects.isCloud(id)) return false;
  const holder = cloudProjects.holder();
  const kept = cloudProjects.with(id, (entry) => entry.saved.token ?? null) ?? null;
  let deleted: boolean;
  try {
    let token = kept;
    if (token === null) {
      const acquired = await remote.acquire(id, holder, false);
      if ("heldBy" in acquired) throw ConvexFailure.function(`${acquired.heldBy} is editing it.`, "locked", null);
      token = acquired.got;
    }
    deleted = await remote.delete(id, token);
  } catch (error) {
    if (!(error instanceof ConvexFailure)) throw error;
    if (error.kind === "unreachable") throw new Error("Can't reach the cloud to delete it there too; try again when you're online.");
    if (error.kind === "function" && error.code === "locked") throw new Error(`Can't delete it: ${error.said}`);
    throw new Error(error.message);
  }
  cloudProjects.forget(id);
  diag.info("cloud", `${id} deleted from the cloud`);
  return deleted;
}

/**
 * The cloud's projects for the home screen, with each one's lock (live only),
 * whether it's on this machine, and this machine's statuses.
 */
export async function list(app: App): Promise<Record<string, unknown>> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null) return { on: false };
  if (!cloudProjects.on()) return { on: false, statuses: cloudProjects.statuses() };
  const holder = cloudProjects.holder();
  let items: unknown[];
  try {
    items = await remote.list();
  } catch (error) {
    const statuses = cloudProjects.statuses();
    if (error instanceof ConvexFailure) {
      return { error: error.message, holder, offline: error.kind === "unreachable", on: true, statuses };
    }
    return { error: diag.messageOf(error), on: true, statuses };
  }
  const statuses = cloudProjects.statuses();
  // Kinds of video the signed-in person can't work on aren't listed (kinds.ts).
  const given = kinds.granted();
  const projects = items.filter((item) => given === null || kinds.mayWork(cloudShape(field(item, "summary")), given)).map((item) => {
    const projectId = field(item, "projectId");
    const id = typeof projectId === "string" ? projectId : "";
    const holderNow = liveHolder(field(item, "lock"));
    return {
      here: holderNow === holder,
      holder: holderNow === null ? null : displayName(holderNow),
      id,
      local: validId(id) && app.store.get(id) !== null,
      // Who started it, from the relay's verified token (null for projects from before).
      created_by: creatorOf(field(item, "createdBy")),
      name: field(item, "name"),
      rev: field(item, "rev"),
      summary: field(item, "summary"),
      updated_by: typeof field(item, "updatedBy") === "string" ? displayName(field(item, "updatedBy") as string) : field(item, "updatedBy"),
      // Its last commit was this computer's (Home's Changed counts this computer's work by its own file's writes).
      updated_here: field(item, "updatedBy") === holder,
      updated_ms: field(item, "updatedAt"),
    };
  });
  return { holder, on: true, projects, statuses };
}

/**
 * The cloud's projects, each one's id, name and rev, of every kind (unlike
 * `list`, which is Home's): null with the cloud off; thrown when it can't be
 * read. What old_copies.ts looks an old copy's original up in.
 */
export async function listed(app: App): Promise<{ id: string; name: string; rev: number }[] | null> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null || !cloudProjects.on()) return null;
  return (await remote.list()).flatMap((item) => {
    const [id, name] = [field(item, "projectId"), field(item, "name")];
    return typeof id === "string" && typeof name === "string" ? [{ id, name, rev: asU64(field(item, "rev")) ?? 0 }] : [];
  });
}

/** This machine's record of cloud project `id`: the cloud rev its copy is based on and whether it has changes not pushed; null for one that isn't a cloud project here. */
export function synced(app: App, id: string): { rev: number; dirty: boolean } | null {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null || !cloudProjects.isCloud(id)) return null;
  return { rev: cloudProjects.savedRev(id), dirty: cloudProjects.dirty(id) };
}

/**
 * On the way out (the window closed, Ctrl-C): pushes what's left and lets
 * every lock go, so a teammate can open them straight away, inside
 * TIMING.QUIT_BUDGET (serve.ts exits then). Each push is written down before
 * it goes and each call may take QUIT_CALL; a push that doesn't finish stays
 * waiting and the next start sends it, knowing it as its own if it did land
 * (`ownSave`), so a lost answer here never counts as a conflict.
 */
export async function shutdown(): Promise<void> {
  if (server === null) return;
  const { cloud: cloudProjects, app } = server;
  if (!cloudProjects.on()) return;
  const held: [string, string, boolean, number][] = [];
  for (const [id, entry] of cloudProjects.projects) {
    if (entry.saved.token !== undefined) held.push([id, entry.saved.token, entry.saved.dirty, entry.saved.rev]);
  }
  const holder = cloudProjects.holder();
  const call = TIMING.QUIT_CALL / 1000;
  // All at once: one slow answer mustn't hold up the rest.
  await Promise.all(held.map(async ([id, token, dirty, base]) => {
    if (dirty) {
      const live = app.store.get(id);
      if (live !== null) {
        const edits = cloudProjects.with(id, (entry) => entry.edits) ?? 0;
        const sent = hooks.outgoing(app, id, live.project);
        cloudProjects.attempting(id, base, JSON.stringify(sent));
        try {
          const rev = await remote.push(sent, base, token, holder, call, call);
          cloudProjects.with(id, (entry) => {
            entry.pushed(rev, edits);
            delete entry.saved.attempt;
          });
        } catch (error) {
          // Left waiting, its attempt written down: pushed (or known as landed) next time.
          diag.warn("cloud", `pushing ${id} on exit: ${diag.messageOf(error)}`);
        }
      }
    }
    try {
      await remote.release(id, token, call);
    } catch {
      // The lease runs out by itself.
    }
    cloudProjects.with(id, (entry) => entry.released());
    // Kept as each one ends: Quit may cut the rest short.
    cloudProjects.persist();
  }));
}

/** Lets go of every lock (the token forgotten). */
export async function releaseAll(app: App): Promise<void> {
  const cloudProjects = cloudOf(app);
  if (cloudProjects === null) return;
  const held = [...cloudProjects.projects].filter(([, entry]) => entry.saved.token !== undefined).map(([id]) => id);
  for (const id of held) await release(cloudProjects, id);
  cloudProjects.persist();
}

// ---------------------------------------------------------------------------
// HTTP routes

/** JSON with sorted keys (a `json!` value), as `Json(value)` answered. */
function sorted(value: unknown, status = 200): Response {
  return new Response(stableStringify(value), { status, headers: { "content-type": "application/json" } });
}

export function routes(router: Router<App>): void {
  router.get("/api/cloud/projects", async ({ app }) => sorted(await list(app)));
  router.get("/api/projects/{id}/cloud", ({ app, params }) => {
    const cloudProjects = cloudOf(app);
    return sorted(cloudProjects === null ? { cloud: false, on: false } : cloudProjects.status(params.id ?? ""));
  });
  router.post("/api/projects/{id}/cloud/open", postOpen);
  router.post("/api/projects/{id}/cloud/close", postClose);
  router.post("/api/projects/{id}/cloud/takeover", async ({ app, params }) => sorted(await refusing(409, () => takeOver(app, params.id ?? ""))));
  router.post("/api/projects/{id}/cloud/upload", async (context) => {
    const given = context.request.headers.get("content-type") === null ? {} : await body(context, "MoveToCloud");
    return sorted(await refusing(400, () => moveToCloud(context.app, context.params.id ?? "", given.footage !== false)));
  });
  router.post("/api/projects/{id}/cloud/backfill", async ({ app, params }) => sorted(await refusing(400, () => cloudMedia.backfill(app, params.id ?? ""))));
  router.get("/api/cloud/held", ({ app }) => sorted({ held: heldHere(app) }));
  router.post("/api/projects/{id}/cloud/release", async ({ app, params }) => sorted(await refusing(409, () => releaseHere(app, params.id ?? ""))));
  router.post("/api/projects/{id}/cloud/take", async ({ app, params }) => sorted(await refusing(409, () => takeHere(app, params.id ?? ""))));
}

/** `work`'s answer, or its failure as `{error}` with `status` (a bug stays a 500). */
async function refusing<T>(status: number, work: () => Promise<T>): Promise<T> {
  try {
    return await work();
  } catch (error) {
    if (error instanceof ApiError || isBug(error)) throw error;
    throw new ApiError(status, diag.messageOf(error));
  }
}

/** serde's word for a JSON value of the wrong type. */
function unexpected(value: unknown): string {
  if (typeof value === "boolean") return `boolean \`${value}\``;
  if (typeof value === "number") return Number.isInteger(value) ? `integer \`${value}\`` : `floating point \`${value}\``;
  if (typeof value === "string") return `string ${JSON.stringify(value)}`;
  if (Array.isArray(value)) return "sequence";
  if (value === null) return "null";
  return "map";
}

async function body(context: RouteContext<App>, struct: string): Promise<Record<string, unknown>> {
  const given = await readJson<unknown>(context);
  if (typeof given !== "object" || given === null || Array.isArray(given)) {
    throw badShape(`invalid type: ${unexpected(given)}, expected struct ${struct}`);
  }
  return given as Record<string, unknown>;
}

/** `{client, heartbeat}` (both defaulted, as serde reads `Client`). */
async function client(context: RouteContext<App>): Promise<{ client: string; heartbeat: boolean }> {
  const given = await body(context, "Client");
  const name = given.client ?? "";
  const heartbeat = given.heartbeat ?? false;
  if (typeof name !== "string") throw badShape(`client: invalid type: ${unexpected(name)}, expected a string`);
  if (typeof heartbeat !== "boolean") throw badShape(`heartbeat: invalid type: ${unexpected(heartbeat)}, expected a boolean`);
  return { client: name, heartbeat };
}

/** The editor opened `id` (and says so again every 30 s while it's open). */
async function postOpen(context: RouteContext<App>): Promise<Response> {
  const { app } = context;
  const id = context.params.id ?? "";
  const given = await client(context);
  // The cache keeps what's open and was open lately (cache_cleanup.ts).
  markOpened(app.store.home, id);
  const cloudProjects = cloudOf(app);
  if (given.heartbeat && cloudProjects !== null) {
    cloudProjects.viewing(id, given.client);
    return sorted(cloudProjects.status(id));
  }
  return sorted(await refusing(404, () => open(app, id, given.client)));
}

async function postClose(context: RouteContext<App>): Promise<Response> {
  const given = await client(context);
  cloudOf(context.app)?.closed(context.params.id ?? "", given.client);
  return sorted({ ok: true });
}

/**
 * For tests elsewhere (`cloud_media`): cloud projects as this machine sees
 * them, each held here (null) or by someone else; nothing global touched.
 */
export function testCloud(home: string, projects: [string, string | null][]): Cloud {
  const made = new Cloud(home, "test");
  for (const [id, holder] of projects) {
    let entry: Entry;
    if (holder === null) {
      entry = new Entry({ rev: 1, dirty: false, token: "lock" });
    } else {
      entry = new Entry({ rev: 0, dirty: false });
      entry.elsewhere(holder, now());
    }
    made.projects.set(id, entry);
  }
  return made;
}
