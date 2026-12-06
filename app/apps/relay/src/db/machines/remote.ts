import type { D1, D1Result, D1Statement } from "../d1";
import type { SqlValue } from "./sql";

/**
 * The deployed Machines object's SQLite as a D1 (D1_REWRITE.md, "The switch": the loader and the way back), so
 * scripts/d1/load.ts and reverse.ts take the object as they take D1 (their `Target.machines`): every statement and
 * batch goes to the object (machines.ts `Machines` /sql), run there in one transaction, through the relay's admin route
 * `POST /v1/admin/machines/sql` (`overRelay`), or straight to the object in tests and the benchmark.
 *
 * The object runs reads at any time and writes only while its data isn't live (the backend state isn't d1): once the
 * farm runs there, only its own functions write it.
 */

export type SqlCall = { sql: string; params: SqlValue[] };
export type SqlAnswer = { results: Record<string, unknown>[]; meta: { changes: number } };
/** Statements to the object, run in one transaction, each one's rows and changes back. */
export type SendSql = (statements: SqlCall[]) => Promise<SqlAnswer[]>;

const valueOf = (value: unknown): SqlValue => {
  if (value === null || value === undefined) return null;
  if (typeof value === "boolean") return value ? 1 : 0;
  if (typeof value === "string" || typeof value === "number") return value;
  throw new Error(`The Machines object takes text, numbers and null, not ${typeof value}.`);
};

class Statement implements D1Statement {
  constructor(
    private readonly send: SendSql,
    readonly call: SqlCall,
  ) {}

  bind(...values: unknown[]): D1Statement {
    return new Statement(this.send, { sql: this.call.sql, params: values.map(valueOf) });
  }

  private async one(): Promise<SqlAnswer> {
    const [answer] = await this.send([this.call]);
    if (answer === undefined) throw new Error("The Machines object didn't answer the statement.");
    return answer;
  }

  async first<T = Record<string, unknown>>(column?: string): Promise<T | null> {
    const row = (await this.one()).results[0];
    if (row === undefined) return null;
    return (column === undefined ? row : row[column]) as T;
  }

  async all<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    const answer = await this.one();
    return { results: answer.results as T[], success: true, meta: { changes: answer.meta.changes, last_row_id: 0 } };
  }

  run<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    return this.all<T>();
  }

  async raw<T = unknown[]>(): Promise<T[]> {
    return (await this.one()).results.map((row) => Object.values(row)) as T[];
  }
}

export function machinesD1(send: SendSql): D1 {
  return {
    prepare: (sql) => new Statement(send, { sql, params: [] }),
    batch: async <T,>(statements: D1Statement[]) => {
      const calls = statements.map((statement) => {
        if (!(statement instanceof Statement)) throw new Error("A batch to the Machines object takes its own statements only.");
        return statement.call;
      });
      return (await send(calls)).map((answer) => ({ results: answer.results as T[], success: true, meta: { changes: answer.meta.changes, last_row_id: 0 } }));
    },
    exec: () => Promise.reject(new Error("The Machines object takes prepared statements (prepare, batch), not exec.")),
  };
}

/** Statements sent through the relay's admin route, as the admin whose Edit token this is. */
export function overRelay(relay: string, token: string, fetcher: typeof fetch = fetch): SendSql {
  return async (statements) => {
    const response = await fetcher(new URL("/v1/admin/machines/sql", relay), { method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" }, body: JSON.stringify({ statements }) });
    const body = (await response.json()) as { answers?: SqlAnswer[]; error?: string };
    if (!response.ok || body.answers === undefined) throw new Error(`The Machines object refused the statements (${response.status}): ${body.error ?? "no answer"}`);
    return body.answers;
  };
}
