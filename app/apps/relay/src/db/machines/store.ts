import type { Answer, Area, Kind, Session, SessionAuth } from "../../backend";
import { stringify } from "../cjson";
import type { D1, D1Statement } from "../d1";
import { ArgsError, newRowId, type PortCtx } from "../port-kit";
import { SCHEMA } from "../rows";
import { creationClock, Docs, touches, type ReadKey, type Written } from "./docs";
import { FARM, kicked, unkicked } from "./farm";
import { Deferred, Refusal, type Denial, type MachinePort, type MachinesCtx, type Who } from "./kit";
import { migrateMachines, type MachinesSql } from "./sql";
import { SUPPORT } from "./support";
import { checkArgs } from "../validate";

/**
 * The farm and remote support on the Machines object's own SQLite (D1_REWRITE.md, "One `Machines` Durable Object per
 * environment"), once the backend state is d1: what the object runs for `/v1/machines/call`, its sockets' live reads,
 * and its alarm. One store per object; the object is single-threaded and every call here runs one at a time
 * (`serial`), each mutation one transaction, so Convex's guarantees hold: a claim is taken once, a project's changes
 * run one at a time across every owner, a short id is the farm's alone.
 *
 * - A kick or an unkick (farm.ts `machine`) is in three steps, each durable: the checks, with the intent kept in
 *   `_kicks`; the denial record in D1 (`accountKicked`, which the accounts Worker reads before any Edit sign-in on the
 *   machine, with the machine's Edit sign-ins ended and audited as accounts.ts `kickMachine` did, one D1 batch with
 *   its change-log entries); then the object's own effects, with the intent cleared. A crash or a D1 failure leaves
 *   the intent, which the alarm finishes (`reconcile`) until it's done.
 * - The alarm (`alarm`) is editFarm:sweep's minute: leases run out, month-old tasks removed, kicks finished. It's
 *   asked for again while there's work it may have to do (`wantsAlarm`).
 * - A live read (`session`) answers at once from the store and again after a committed write that changes its
 *   answer, as Convex's subscriptions did; who's reading is the connection's current token's person. As Convex, it's
 *   read again only when a commit wrote a row within what it read last (docs.ts `tracked`, `touches`), and the
 *   commits of a burst (every machine's heartbeat at once) are read for once, PUSH_MS after the first, or longer
 *   after a costly read (an export's 1000 chunks, `READ_ROWS_PER_MS`) so reading never takes most of the object's
 *   time: with every Edit's watches on one object, reading each after every write made a round of 60 heartbeats take
 *   ~2 s, not ~50 ms (scripts/d1/bench-machines.ts).
 * - Every write's change-log entry comes from the tables' triggers, in the write's own transaction.
 */

export const ALARM_MS = 60_000;
/** A commit's live reads are read again this long after it, with those of any commit made meanwhile. */
export const PUSH_MS = 50;
/**
 * Rows a flush of the live reads reads in a millisecond, at half of what the object managed in workerd on mandalorian
 * (~80): the next flush waits at least as long as the last one's rows would take at this rate, so reading takes at
 * most about a third of the object's time (its clock can't time a read: it stands still until the next I/O).
 */
const READ_ROWS_PER_MS = 40;
/** However costly the last flush, the next is at most this long after a commit. */
const PUSH_MAX_MS = 1_000;
/** A kick's sign-ins are ended again until none is left (one made between the read and the batch). */
const KICK_PASSES = 3;
const LIST_LIMIT = 1_000;
const APP = "edit";

const PORTS: Record<Area, Record<string, MachinePort>> = { farm: FARM, support: SUPPORT };

/** D1 couldn't take the kick's denial record now: the alarm finishes it. */
export class DenialPending extends Error {}

export type StoreDeps = {
  /** The environment's D1 (the denial record). Absent: kicks can't be made. */
  d1?: D1;
  now?: () => number;
  /** Bytes for new rows' ids. */
  ids?: (length: number) => Uint8Array;
  /** `_creationTime` for new rows (one clock for D1's and the object's, as Convex has one). */
  created?: () => number;
  /** How long after a commit its live reads are read again (PUSH_MS); 0: at once, before the call answers (tests). */
  pushMs?: number;
};

type Listener = {
  area: Area;
  name: string;
  args: Record<string, unknown>;
  who: () => Who | null;
  last: string | null;
  /** What its last read read (null: not read yet). */
  reads: ReadKey[] | null;
  /** A commit wrote within what it read: read again at the next flush. */
  dirty: boolean;
  onValue: (value: unknown) => void;
  onError: (message: string) => void;
  ended: boolean;
};

export class MachinesStore {
  readonly db: Docs;
  private readonly now: () => number;
  private readonly ids: (length: number) => Uint8Array;
  private readonly created: () => number;
  private readonly listeners = new Set<Listener>();
  private queue: Promise<unknown> = Promise.resolve();
  private flushing: ReturnType<typeof setTimeout> | null = null;
  /** Rows the last flush read. */
  private lastFlushRows = 0;

  constructor(
    readonly sql: MachinesSql,
    private readonly deps: StoreDeps = {},
  ) {
    this.now = deps.now ?? (() => Date.now());
    this.ids = deps.ids ?? ((length) => crypto.getRandomValues(new Uint8Array(length)));
    this.created = deps.created ?? creationClock(this.now);
    this.db = new Docs(sql, this.ids, this.created);
  }

  /** Its tables made or brought up to date (machines-migrations). */
  migrate(): string[] {
    return migrateMachines(this.sql);
  }

  /**
   * The Convex table numbers its new rows' ids carry, copied once from D1's `_tables` (the loader's copy of Convex's,
   * so an id made here is one Convex could have made and the way back keeps it). Without D1 or before the snapshot is
   * loaded there are none, and an insert says so.
   */
  async numbers(): Promise<void> {
    const d1 = this.deps.d1;
    const held = new Set(this.sql.all('SELECT "name" FROM "_tables"').map((row) => String(row.name)));
    const names = Object.entries(SCHEMA.tables)
      .filter(([name, table]) => table.home === "machines" && !held.has(name))
      .map(([name]) => name);
    if (d1 === undefined || names.length === 0) return;
    const rows = (await d1.prepare(`SELECT "name", "number" FROM "_tables" WHERE "name" IN (${names.map(() => "?").join(", ")})`).bind(...names).all<{ name: string; number: number }>()).results ?? [];
    this.sql.transaction(() => {
      for (const row of rows) this.sql.run('INSERT OR IGNORE INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)', row.name, row.number);
    });
  }

  private ctx(): MachinesCtx {
    return { db: this.db, now: this.now };
  }

  /** `fn` as one transaction; the rows it wrote are kept for the live reads only when it commits. */
  private commit<T>(fn: () => T): T {
    const mark = this.db.written.length;
    try {
      return this.sql.transaction(fn);
    } catch (error) {
      this.db.written.length = mark;
      throw error;
    }
  }

  /** One at a time, in the order asked (a kick's D1 step awaits; nothing else may run meanwhile). */
  private serial<T>(fn: () => Promise<T> | T): Promise<T> {
    const run = this.queue.then(fn, fn);
    this.queue = run.catch(() => {});
    return run;
  }

  /** One of the farm's or remote support's functions, as `who` (null: no one signed in), in Convex's answer shape. */
  call(area: Area, kind: Kind, name: string, args: Record<string, unknown>, who: Who | null): Promise<Answer> {
    return this.serial(async () => {
      const port = Object.hasOwn(PORTS[area] ?? {}, name) ? PORTS[area][name] : undefined;
      if (port === undefined || port.kind !== kind) return { status: "error", errorMessage: `Could not find public function for '${area === "farm" ? "editFarm" : "editSupport"}:${name}'.` };
      try {
        checkArgs(args, port.args);
        if (kind === "query") return { status: "success", value: port.run(this.ctx(), who, args) ?? null };
        return { status: "success", value: (await this.mutate(port, who, args)) ?? null };
      } catch (error) {
        return answerOf(error, `${area}:${name}`);
      }
    });
  }

  /** A mutation: one transaction, or a kick's three steps; every watch is told after each commit. */
  private async mutate(port: MachinePort, who: Who | null, args: Record<string, unknown>): Promise<unknown> {
    const value = this.commit(() => {
      const out = port.run(this.ctx(), who, args);
      if (out instanceof Deferred) this.sql.run('INSERT OR REPLACE INTO "_kicks" ("machineId", "action", "by", "at", "tries", "lastError") VALUES (?, ?, ?, ?, 0, NULL)', out.denial.machineId, out.denial.action, out.denial.by, out.denial.at);
      return out;
    });
    if (!(value instanceof Deferred)) {
      this.changed();
      return value;
    }
    try {
      await this.denial(value.denial);
    } catch (error) {
      this.sql.run('UPDATE "_kicks" SET "tries" = "tries" + 1, "lastError" = ? WHERE "machineId" = ?', String(error instanceof Error ? error.message : error).slice(0, 500), value.denial.machineId);
      throw new DenialPending(`Edit's cloud couldn't record that ${value.denial.action} just now: it finishes on its own within a minute.`);
    }
    const done = this.commit(() => {
      const out = value.complete(this.ctx());
      this.sql.run('DELETE FROM "_kicks" WHERE "machineId" = ?', value.denial.machineId);
      return out;
    });
    this.changed();
    return done;
  }

  /** The denial record in D1, and for a kick the machine's Edit sign-ins ended with their audit lines (accounts.ts `kickMachine`, `letMachineBack`). Safe to do again. */
  private async denial(denial: Denial): Promise<void> {
    const d1 = this.deps.d1;
    if (d1 === undefined) throw new Error("This relay has no D1 database bound.");
    const ctx: PortCtx = { db: d1, now: this.now, random: this.ids, origin: "" };
    if (denial.action === "unkick") {
      await d1.prepare('DELETE FROM "accountKicked" WHERE "machine" = ? AND "app" = ?').bind(denial.machineId, APP).run();
      return;
    }
    for (let pass = 0; pass < KICK_PASSES; pass++) {
      const statements: D1Statement[] = [];
      const had = await d1.prepare('SELECT 1 AS "one" FROM "accountKicked" WHERE "machine" = ? AND "app" = ? LIMIT 1').bind(denial.machineId, APP).first();
      if (had === null) {
        const id = await newRowId(ctx, "accountKicked");
        statements.push(
          d1
            .prepare('INSERT INTO "accountKicked" ("_id", "_creationTime", "machine", "app", "by", "at") SELECT ?, ?, ?, ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM "accountKicked" WHERE "machine" = ? AND "app" = ?)')
            .bind(id, this.created(), denial.machineId, APP, denial.by, this.now(), denial.machineId, APP),
        );
      }
      const sessions = (await d1.prepare('SELECT "_id", "personId", "app", "label" FROM "accountSessions" WHERE "machine" = ? ORDER BY "_creationTime", "_id" LIMIT ?').bind(denial.machineId, LIST_LIMIT).all<{ _id: string; personId: string; app: string; label: string | null }>()).results.filter((session) => session.app === APP);
      if (statements.length === 0 && sessions.length === 0) return;
      for (const session of sessions) {
        const person = await d1.prepare('SELECT "_id", "email" FROM "accountPeople" WHERE "_id" = ?').bind(session.personId).first<{ _id: string; email: string }>();
        statements.push(d1.prepare('DELETE FROM "accountSessions" WHERE "_id" = ?').bind(session._id));
        const id = await newRowId(ctx, "accountAudit");
        // Only for a sign-in this batch ended: one signed out (or ended by another pass) since it was read gets none.
        // `changes()` is the DELETE's own count, not its change-log trigger's.
        statements.push(
          d1
            .prepare('INSERT INTO "accountAudit" ("_id", "_creationTime", "at", "by", "byEmail", "action", "personId", "email", "detail") SELECT ?, ?, ?, NULL, ?, ?, ?, ?, ? WHERE changes() > 0')
            .bind(id, this.created(), this.now(), `kick by ${denial.by}`, "sessions.kicked", person?._id ?? null, person?.email ?? null, stringify({ app: APP, machine: denial.machineId, label: session.label })),
        );
      }
      await d1.batch(statements);
    }
  }

  /** A kick or unkick left half done (`_kicks`): its denial record made sure of, then its own effects, once. */
  async reconcile(): Promise<number> {
    return this.serial(async () => {
      const left = this.sql.all('SELECT "machineId", "action", "by", "at" FROM "_kicks" ORDER BY "at"') as unknown as Denial[];
      let done = 0;
      for (const denial of left) {
        try {
          await this.denial(denial);
        } catch (error) {
          this.sql.run('UPDATE "_kicks" SET "tries" = "tries" + 1, "lastError" = ? WHERE "machineId" = ?', String(error instanceof Error ? error.message : error).slice(0, 500), denial.machineId);
          continue;
        }
        this.commit(() => {
          const m = this.db.unique("editMachines", "by_machine", [denial.machineId]);
          if (m !== null && denial.action === "kick" && m.status !== "kicked") kicked(this.ctx(), m._id, denial.by, denial.at);
          if (m !== null && denial.action === "unkick" && m.status === "kicked") unkicked(this.ctx(), m._id, denial.at);
          this.sql.run('DELETE FROM "_kicks" WHERE "machineId" = ?', denial.machineId);
        });
        done++;
      }
      if (done > 0) this.changed();
      return done;
    });
  }

  /** editFarm:sweep, as the alarm runs it each minute, then any kick left half done. */
  async alarm(): Promise<{ expired: number; removed: number }> {
    const swept = await this.serial(() => {
      const out = this.commit(() => FARM.sweep!.run(this.ctx(), null, {})) as { expired: number; removed: number };
      this.changed();
      return out;
    });
    await this.reconcile();
    return swept;
  }

  /** Whether the alarm has work it may have to do: a lease to run out, an ended task to remove one day, a kick to finish. */
  wantsAlarm(): boolean {
    return this.sql.all(`SELECT 1 FROM "editTasks" WHERE "state" = 'running' OR "endedAt" IS NOT NULL LIMIT 1`).length > 0 || this.sql.all('SELECT 1 FROM "_kicks" LIMIT 1').length > 0;
  }

  // ---------------------------------------------------------------- live reads

  /** A connection's live reads (machines.ts `Hub`), as the person its token names. */
  session(auth: SessionAuth): Session {
    const mine = new Set<Listener>();
    const who = () => whoOfToken(auth.token());
    const drop = (listener: Listener) => {
      listener.ended = true;
      mine.delete(listener);
      this.listeners.delete(listener);
      this.db.watching = this.listeners.size > 0;
    };
    return {
      watch: (area, name, args, onValue, onError) => {
        const listener: Listener = { area, name, args, who, last: null, reads: null, dirty: true, onValue, onError, ended: false };
        mine.add(listener);
        this.listeners.add(listener);
        this.db.watching = true;
        queueMicrotask(() => this.read(listener));
        return () => drop(listener);
      },
      healthy: () => true,
      renewed: () => {
        // A renewed token may say other permissions: every watch read again as it.
        for (const listener of mine) this.read(listener);
      },
      close: () => {
        for (const listener of [...mine]) drop(listener);
      },
    };
  }

  /** After a commit: the live reads it could have changed are read again (at once, or with the burst's, PUSH_MS on). */
  changed(): void {
    const written = this.db.written;
    this.db.written = [];
    if (written.length > 0) {
      const byTable = new Map<string, Written[]>();
      for (const one of written) byTable.set(one.table, [...(byTable.get(one.table) ?? []), one]);
      for (const listener of this.listeners) {
        if (listener.dirty) continue;
        listener.dirty = listener.reads === null || listener.reads.some((read) => (byTable.get(read.table) ?? []).some((one) => touches(read, one)));
      }
    }
    const least = this.deps.pushMs ?? PUSH_MS;
    if (least <= 0) return this.flush();
    if (this.flushing !== null) return;
    // Counted from when this commit's call is over: the object's clock stood still while it ran, so a timer set now
    // would be due already after a long one (a chunk's finish places ~1000 tasks again).
    const wait = Math.min(PUSH_MAX_MS, Math.max(least, this.lastFlushRows / READ_ROWS_PER_MS));
    this.flushing = setTimeout(() => (this.flushing = setTimeout(() => this.flush(), wait)), 0);
  }

  /** Every live read a commit marked, read again: those whose answer changed hear it. */
  private flush(): void {
    if (this.flushing !== null) clearTimeout(this.flushing);
    this.flushing = null;
    const before = this.db.rowsRead;
    for (const listener of [...this.listeners]) if (listener.dirty) this.read(listener);
    this.lastFlushRows = this.db.rowsRead - before;
  }

  private read(listener: Listener): void {
    if (listener.ended) return;
    listener.dirty = false;
    const port = PORTS[listener.area]?.[listener.name];
    if (port === undefined || port.kind !== "query") return this.fail(listener, `Could not find public function for '${listener.name}'.`);
    let value: unknown;
    try {
      checkArgs(listener.args, port.args);
      const run = this.db.tracked(() => port.run(this.ctx(), listener.who(), listener.args));
      listener.reads = run.reads;
      value = run.value ?? null;
    } catch (error) {
      const answer = answerOf(error, `${listener.area}:${listener.name}`);
      return this.fail(listener, answer.status === "error" ? answer.errorMessage : "Server Error");
    }
    const text = JSON.stringify(value);
    if (text === listener.last) return;
    listener.last = text;
    listener.onValue(value);
  }

  private fail(listener: Listener, message: string): void {
    // A query's error ends its watch, as Convex's did: its owner makes it again.
    listener.ended = true;
    this.listeners.delete(listener);
    this.db.watching = this.listeners.size > 0;
    listener.onError(message);
  }
}

/** A port's refusal or crash as Convex's answer: a refusal's words as its message and data (as backend/convex.ts passes Convex's on). */
function answerOf(error: unknown, path: string): Answer {
  if (error instanceof Refusal) return { status: "error", errorMessage: error.data, errorData: error.data };
  if (error instanceof ArgsError) return { status: "error", errorMessage: `ArgumentValidationError: ${error.message}` };
  if (error instanceof DenialPending) return { status: "error", errorMessage: error.message };
  console.error(`machines ${path}: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
  return { status: "error", errorMessage: "Server Error" };
}

/** Who a token the relay verified names (its claims, read again: the relay checked its signature). */
export function whoOfToken(token: string): Who | null {
  try {
    const part = token.split(".")[1] ?? "";
    const bytes = Uint8Array.from(atob(part.replace(/-/g, "+").replace(/_/g, "/")), (char) => char.charCodeAt(0));
    const claims = JSON.parse(new TextDecoder().decode(bytes)) as Record<string, unknown>;
    if (typeof claims.sub !== "string" || claims.sub === "") return null;
    return whoOf({ sub: claims.sub, admin: claims.admin === true, perms: Array.isArray(claims.perms) ? claims.perms.filter((one): one is string => typeof one === "string") : [], name: typeof claims.name === "string" && claims.name !== "" ? claims.name : undefined });
  } catch {
    return null;
  }
}

/** The relay's verified caller (auth.ts `Caller`) as a port's `Who`. */
export function whoOf(found: { sub: string; admin: boolean; perms: string[]; name?: string }): Who {
  return { subject: found.sub, admin: found.admin, perms: found.perms, ...(found.name === undefined ? {} : { name: found.name }) };
}

/** Every function the object ports, by Convex name (for the backend state's `missing` list). */
export const MACHINE_FUNCTIONS: string[] = [...Object.keys(FARM).map((name) => `editFarm:${name}`), ...Object.keys(SUPPORT).map((name) => `editSupport:${name}`)];
