/**
 * The effects' render slot: one render draws at a time on this Mac (an 8 GB
 * Mac holds one render's Chromes), but renders take turns at a chunk's end
 * (effects.ts `drawAndJoin`), so one project's half-hour render no longer
 * holds every other project's for as long as it runs (Sphe's M4, Nov 18: a
 * 17,460-frame render blocked ~30 short ones of another project for most of
 * an hour, and a title-card export gave up after 10 minutes behind it).
 *
 * Who goes next: a render someone waits on now (an export, a tool) ahead of
 * the rest; then one of a project someone is working on here (its editor
 * open, the agent's tools or turn on it), ahead of idle projects' renders
 * (Dec 1, #31: case-papers, for the edit being worked on, waited 25 minutes
 * behind another project's render); then one waiting longer than `ageMs`.
 * One waiting `STARVED_AGES` of those counts as waited on, so a long render
 * still finishes; among equals, the project served longest ago (round
 * robin across projects), then the one asking first. A render whose code
 * changed since it asked is dropped before it's given the slot. The render
 * drawing gives way at a chunk's end to another project's that goes ahead of
 * it, at once when that one is waited on and it isn't, else once it has held
 * the slot `sliceMs` (each change of render loads its pages again: turns at
 * every chunk would spend a long render's time loading). Within a project a
 * render gives way only to one someone waits on when nobody waits on it: a
 * 65-second export sat behind the same video's quarter-hour graphic, which it
 * doesn't show (Nov 23).
 */

/** A render asking for the slot. */
export interface Asking {
  project: string;
  /** Someone waits on it now (an export, a tool): ahead of renders nobody waits on. */
  urgent: () => boolean;
  /** Its code changed since it asked: dropped, never drawn. */
  stale: () => boolean;
  /** Someone is working on its project here now (its editor open, the agent on it): ahead of idle projects' renders. */
  active?: () => boolean;
  /** Drawn without the graphics card (a 2D/canvas page forced to software raster): it may use a software-only slot beside the GPU slot. */
  software?: boolean;
  /**
   * When this render first asked, kept across the turns it gives way between (renderNow's): among its project's
   * renders of the same standing, the one asked first goes on first. Without it a render that gave way asked again as
   * the newest, and the next turn went to its sibling, so an export's big graphics took turns and none finished
   * (#73, Dec 4: nggty's court-e and court-h, every five minutes, beside another project's long-waiting renders).
   */
  order?: number;
  /**
   * Why the machine-wide scheduler keeps this render out of the slot now (memory short with an agent turn waiting,
   * or the heavy-work budget full), or null. Urgent renders answer null. One holding the slot gives way at a chunk's
   * end while this answers non-null.
   */
  heldBack?: () => string | null;
}

/** A render's turn with the slot. */
export interface Turn {
  /** How long it waited in the line for this turn (ms). */
  waited: number;
  /** Whether it should give the slot up now (at a chunk's end): another project's render goes ahead of it. */
  shouldYield: () => boolean;
  /** Gives the slot up (once; again is nothing). */
  release: () => void;
}

interface Waiter {
  asking: Asking;
  since: number;
  grant: (turn: Turn) => void;
  fail: (error: Error) => void;
}

export interface TurnHooks {
  /** How long a render holds the slot before another project's of the same standing gets it. */
  sliceMs: number;
  /** How long a render nobody waits on waits before it counts as waited on. */
  ageMs: number;
  /** Extra slots only software-drawn renders may use (beside the one GPU-capable slot). */
  softwareSlots?: number;
  now: () => number;
}

/** A render holding a slot: since when, its standing then but for being waited on, and whether the slot is software-only. */
interface Held {
  asking: Asking;
  at: number;
  base: number;
  software: boolean;
}

/** After this many `ageMs`, a render nobody waits on counts as waited on (30 minutes at five). */
const STARVED_AGES = 6;

export class Turns {
  private readonly line: Waiter[] = [];
  private readonly held: Held[] = [];
  /** Each project's last turn, by count: the lowest went longest ago. */
  private readonly served = new Map<string, number>();
  /** When each project last held the slot (its turn's end, or its start while it holds): how long a project went without. */
  private readonly heldAt = new Map<string, number>();
  private count = 0;

  constructor(
    private readonly hooks: TurnHooks,
    /** The error a render dropped as stale is failed with. */
    private readonly dropped: () => Error,
  ) {}

  /** Waits for the slot: answers with the turn, or fails with `dropped()` once its code changes while it waits. */
  take(asking: Asking): Promise<Turn> {
    return new Promise<Turn>((grant, fail) => {
      this.line.push({ asking, since: this.hooks.now(), grant, fail });
      this.next();
    });
  }

  /** How many renders wait for the slot. */
  waiting(): number {
    return this.line.length;
  }

  /** Looks at the line again after a scheduler hold may have ended (memory freed, heavy work finished). */
  poke(): void {
    this.next();
  }

  /**
   * 0: someone waits on it now (an export, a tool); 1: its project is being worked on here; 2: waiting longer than
   * `ageMs`; 3: the rest. One that's waited on goes before ones that are only old (Nov 27, mandalorian: with five
   * projects' renders queued for hours every one counted as old, and Gen Alpha's export waited on its new key lines
   * while the slot went round the other four).
   */
  private tier(waiter: Waiter, now: number): number {
    if (waiter.asking.urgent()) return 0;
    return this.standing(waiter.asking, now - waiter.since, now);
  }

  /**
   * A render's tier but for being waited on now: starved (as good as waited on), worked on here, old, or the rest.
   * Starved and old go by how long its project went without the slot, not each render's own wait: a project's backlog
   * of renders all asked an hour ago counted each as starved in turn, so it took every other turn from an export's
   * graphics for as long as the backlog lasted (#73: half the slot, the export's wait nearly doubled), and within a
   * project the render that had just given way ranked below its siblings that hadn't started, so they took turns. Now
   * a project starved gets one turn, its next counting as starved only once the project has gone without for as long
   * again, and its own renders rank alike, the one asked first (`order`) going on first.
   */
  private standing(asking: Asking, waited: number, now: number): number {
    const without = Math.min(waited, now - (this.heldAt.get(asking.project) ?? Number.NEGATIVE_INFINITY));
    // Long enough and it counts as waited on all the same: nobody's render waits for ever behind another's export.
    if (without >= this.hooks.ageMs * STARVED_AGES) return 0;
    if (asking.active?.() === true) return 1;
    return without >= this.hooks.ageMs ? 2 : 3;
  }

  private dropStale(): void {
    for (let at = this.line.length - 1; at >= 0; at--) {
      const waiter = this.line[at]!;
      let stale = false;
      try {
        stale = waiter.asking.stale();
      } catch {
        // Unreadable now: left to fail its own way when drawn.
      }
      if (!stale) continue;
      this.line.splice(at, 1);
      waiter.fail(this.dropped());
    }
  }

  /** The waiter that goes next among `among`, or null. */
  private best(among: Waiter[], now: number): Waiter | null {
    let found: Waiter | null = null;
    let rank: [number, number, number] = [0, 0, 0];
    for (const waiter of among) {
      const mine: [number, number, number] = [this.tier(waiter, now), this.served.get(waiter.asking.project) ?? -1, waiter.asking.order ?? waiter.since];
      if (found === null || mine[0] < rank[0] || (mine[0] === rank[0] && (mine[1] < rank[1] || (mine[1] === rank[1] && mine[2] < rank[2])))) {
        found = waiter;
        rank = mine;
      }
    }
    return found;
  }

  private next(): void {
    if (!this.room()) return;
    this.dropStale();
    const now = this.hooks.now();
    const eligible = this.line.filter((waiter) => waiter.asking.heldBack?.() == null && this.fits(waiter.asking));
    const waiter = this.best(eligible, now);
    if (waiter === null) return;
    this.line.splice(this.line.indexOf(waiter), 1);
    const waited = now - waiter.since;
    // What it holds the slot as besides being waited on now: one given the slot while waited on keeps an old one's standing.
    const base = Math.min(this.standing(waiter.asking, waited, now), waiter.asking.urgent() ? 2 : 3);
    // The GPU-capable slot first; a software render takes a software-only slot only once that one is held.
    const software = this.held.some((one) => !one.software);
    const held: Held = { asking: waiter.asking, at: now, base, software };
    this.held.push(held);
    this.served.set(waiter.asking.project, ++this.count);
    this.heldAt.set(waiter.asking.project, now);
    let released = false;
    waiter.grant({
      waited: now - waiter.since,
      shouldYield: () => !released && this.shouldYield(held),
      release: () => {
        if (released) return;
        released = true;
        this.heldAt.set(held.asking.project, this.hooks.now());
        const at = this.held.indexOf(held);
        if (at >= 0) this.held.splice(at, 1);
        this.next();
      },
    });
    // Both slots can be filled from one line before either first turn's continuation runs.
    this.next();
  }

  private softwareSlots(): number {
    return Math.max(0, this.hooks.softwareSlots ?? 0);
  }

  /** Whether any slot can take another render. */
  private room(): boolean {
    return !this.held.some((one) => !one.software) || this.held.filter((one) => one.software).length < this.softwareSlots();
  }

  /** Whether `asking` can take a slot free now. */
  private fits(asking: Asking): boolean {
    if (!this.held.some((one) => !one.software)) return true;
    return asking.software === true && this.held.filter((one) => one.software).length < this.softwareSlots();
  }

  private shouldYield(held: Held): boolean {
    this.dropStale();
    const now = this.hooks.now();
    // The machine's memory or heavy-work budget is needed elsewhere (scheduler.ts): give way at this chunk's end even
    // when no other render is eligible yet, so the slot isn't taken straight back while the hold stands.
    if (held.asking.heldBack?.() != null) return true;
    if (!held.asking.urgent() && this.line.some((waiter) => waiter.asking.project === held.asking.project && waiter.asking.urgent())) return true;
    const rival = this.best(
      this.line.filter((waiter) => waiter.asking.project !== held.asking.project && waiter.asking.heldBack?.() == null && (!held.software || waiter.asking.software === true)),
      now,
    );
    if (rival === null) return false;
    const theirs = this.tier(rival, now);
    const mine = held.asking.urgent() ? 0 : Math.min(held.base, held.asking.active?.() === true ? 1 : 3);
    if (theirs !== mine) return theirs < mine;
    return now - held.at >= this.hooks.sliceMs;
  }
}
